//! Compact APP v3 receiver core and isolated deterministic regression tests.
//! Stage has temporary event and unlinkable-per-period pseudonyms. Sealed output
//! contains only aggregate scopes and distributions; auth/activity is separate.
use super::*;

use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::Transaction;

pub(super) const GRACE: i64 = 14;
// Absolute durable ceilings; operators may lower each daily budget, never
// raise it without a reviewed schema/capacity change. No lifetime install cap.
const MAX_DAILY_REGISTRATIONS: i64 = 1000;
const MAX_DAILY_NEW_RAIDS: i64 = 5000;
const MAX_DAILY_CORRECTIONS: i64 = 5000;
#[derive(Clone, Copy)]
struct QuotaPolicy {
    registrations: i64,
    new_raids: i64,
    corrections: i64,
}
impl QuotaPolicy {
    const fn maximum() -> Self {
        Self {
            registrations: MAX_DAILY_REGISTRATIONS,
            new_raids: MAX_DAILY_NEW_RAIDS,
            corrections: MAX_DAILY_CORRECTIONS,
        }
    }
    fn bound(value: Option<&str>, max: i64) -> R<i64> {
        match value {
            None => Ok(max),
            Some(v) => v
                .parse::<i64>()
                .ok()
                .filter(|n| (1..=max).contains(n))
                .ok_or(StatusCode::SERVICE_UNAVAILABLE),
        }
    }
    fn configured() -> R<Self> {
        fn setting(name: &str, max: i64) -> R<i64> {
            match std::env::var(name) {
                Ok(v) => QuotaPolicy::bound(Some(&v), max),
                Err(std::env::VarError::NotPresent) => QuotaPolicy::bound(None, max),
                Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
            }
        }
        Ok(Self {
            registrations: setting("APP_V3_REGISTRATIONS_PER_DAY", MAX_DAILY_REGISTRATIONS)?,
            new_raids: setting("APP_V3_NEW_RAIDS_PER_DAY", MAX_DAILY_NEW_RAIDS)?,
            corrections: setting("APP_V3_CORRECTIONS_PER_DAY", MAX_DAILY_CORRECTIONS)?,
        })
    }
}
const PILOT_PER_KEY_RECEIPTS: i64 = 200;
const STAGE: &str = "
CREATE TABLE erase_control(id INTEGER PRIMARY KEY CHECK(id=1),phase INTEGER NOT NULL CHECK(phase IN (1,2,3,4)),operation BLOB NOT NULL CHECK(length(operation)=16),base_serial INTEGER NOT NULL CHECK(base_serial>=0),base_digest BLOB NOT NULL CHECK(length(base_digest)=32),expected_facts INTEGER NOT NULL CHECK(expected_facts>=0 AND (phase=1 OR expected_facts=0)),subject_commit BLOB CHECK((phase=1 AND ((subject_commit IS NOT NULL AND length(subject_commit)=32) OR (subject_commit IS NULL AND expected_facts=0))) OR (phase<>1 AND subject_commit IS NULL)),scope_evidence TEXT CHECK((phase=1 AND scope_evidence IS NOT NULL AND length(scope_evidence)<=256) OR (phase<>1 AND scope_evidence IS NULL)));
CREATE TABLE period_keys(kind TEXT,first_day INTEGER,last_day INTEGER,secret BLOB NOT NULL CHECK(length(secret)=32),key_digest BLOB NOT NULL CHECK(length(key_digest)=32),PRIMARY KEY(kind,first_day,last_day)) WITHOUT ROWID;
CREATE TABLE closed_periods(kind TEXT,first_day INTEGER,last_day INTEGER,closed_on INTEGER NOT NULL,facts INTEGER NOT NULL,evidence BLOB NOT NULL CHECK(length(evidence)=32),PRIMARY KEY(kind,first_day,last_day)) WITHOUT ROWID;
CREATE TABLE sealed_watermark(id INTEGER PRIMARY KEY CHECK(id=1),day INTEGER NOT NULL);
INSERT INTO sealed_watermark VALUES(1,-1);
CREATE TABLE archive_control(id INTEGER PRIMARY KEY CHECK(id=1),store_id BLOB NOT NULL CHECK(length(store_id)=16),closed_through INTEGER NOT NULL,last_digest BLOB,last_first INTEGER);
INSERT INTO archive_control VALUES(1,randomblob(16),-1,NULL,NULL);
CREATE TABLE ledger_control(id INTEGER PRIMARY KEY CHECK(id=1),serial INTEGER NOT NULL,digest BLOB,verified INTEGER NOT NULL,archive_cursor INTEGER NOT NULL);
INSERT INTO ledger_control VALUES(1,0,NULL,-1,-1);
CREATE TABLE continuity(id INTEGER PRIMARY KEY CHECK(id=1),seq INTEGER NOT NULL,maintenance_day INTEGER NOT NULL);
INSERT INTO continuity VALUES(1,0,-1);
-- Sticky fault: a corrupted due period was discarded for privacy, never
-- permit its incomplete candidate projection to reach the durable archive.
CREATE TABLE retention_fault(id INTEGER PRIMARY KEY CHECK(id=1),fault INTEGER NOT NULL CHECK(fault IN (0,1)));
INSERT INTO retention_fault VALUES(1,0);
CREATE TABLE archive_prepared(id INTEGER PRIMARY KEY CHECK(id=1),store_id BLOB NOT NULL,first_day INTEGER NOT NULL,through_day INTEGER NOT NULL,k INTEGER NOT NULL,logical_digest BLOB NOT NULL,file_digest BLOB);
CREATE TABLE cycle_bounds(id TEXT PRIMARY KEY,first_day INTEGER NOT NULL,last_day INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE privacy_counts(kind TEXT,first_day INTEGER,last_day INTEGER,mode INTEGER,map INTEGER,role INTEGER,cycle TEXT,n INTEGER NOT NULL,largest_raids INTEGER NOT NULL,total_raids INTEGER NOT NULL,out_n INTEGER NOT NULL,max_out INTEGER NOT NULL,max_surv INTEGER NOT NULL,max_killed INTEGER NOT NULL,kills_n INTEGER NOT NULL,max_kills INTEGER NOT NULL,sec_n INTEGER NOT NULL,max_sec INTEGER NOT NULL,xp_n INTEGER NOT NULL,max_xp INTEGER NOT NULL,PRIMARY KEY(kind,first_day,last_day,mode,map,role,cycle)) WITHOUT ROWID;
CREATE TABLE staged_events(event_id BLOB PRIMARY KEY,day INTEGER NOT NULL,day_slot BLOB NOT NULL,revision INTEGER NOT NULL,fingerprint BLOB NOT NULL,mode INTEGER NOT NULL,map INTEGER NOT NULL,role INTEGER NOT NULL,cycle TEXT NOT NULL,cycle_first INTEGER NOT NULL,cycle_last INTEGER NOT NULL,outcome INTEGER NOT NULL,kills INTEGER,seconds INTEGER,xp INTEGER,extras BLOB NOT NULL,week_slot BLOB NOT NULL CHECK(length(week_slot)=32),day_tag BLOB NOT NULL CHECK(length(day_tag)=16),week_tag BLOB NOT NULL CHECK(length(week_tag)=16)) WITHOUT ROWID;
CREATE INDEX staged_owner_day ON staged_events(day,day_slot);
CREATE INDEX staged_week_order ON staged_events((day-((day+3)%7)),week_slot);
-- On day expiration, remove event ID/fingerprint/day slot. Only the compact
-- contribution and scoped weekly token survive until the week ends + grace.
CREATE TABLE week_pending(day INTEGER NOT NULL,slot BLOB NOT NULL CHECK(length(slot)=32),mode INTEGER NOT NULL,map INTEGER NOT NULL,role INTEGER NOT NULL,cycle TEXT NOT NULL,outcome INTEGER NOT NULL,kills INTEGER,seconds INTEGER,xp INTEGER,extras BLOB NOT NULL,week_tag BLOB NOT NULL CHECK(length(week_tag)=16));
CREATE INDEX week_pending_order ON week_pending((day-((day+3)%7)),slot);
CREATE TABLE receipt_quota(day INTEGER,slot BLOB,accepted INTEGER NOT NULL CHECK(accepted BETWEEN 0 AND 200),PRIMARY KEY(day,slot)) WITHOUT ROWID;
CREATE TABLE receipt_totals(day INTEGER PRIMARY KEY,accepted INTEGER NOT NULL,new_raids INTEGER NOT NULL CHECK(new_raids BETWEEN 0 AND 5000),corrections INTEGER NOT NULL CHECK(corrections BETWEEN 0 AND 5000),erased_accepted INTEGER NOT NULL DEFAULT 0 CHECK(erased_accepted>=0 AND erased_accepted<=accepted),CHECK(accepted=new_raids+corrections));
-- Persist the UTC receipt-day high-water mark even after quota detail expires.
-- Recovery can conservatively close a receipt day without fabricating counts.
CREATE TABLE receipt_guard(id INTEGER PRIMARY KEY CHECK(id=1),day_floor INTEGER NOT NULL,blocked_through INTEGER NOT NULL);
INSERT INTO receipt_guard VALUES(1,-1,-1);
CREATE TABLE daily_totals(day INTEGER,mode INTEGER,map INTEGER,role INTEGER,cycle TEXT,raids INTEGER NOT NULL,known_outcome INTEGER NOT NULL,survived INTEGER NOT NULL,killed INTEGER NOT NULL,kills INTEGER NOT NULL,known_kills INTEGER NOT NULL,seconds INTEGER NOT NULL,known_seconds INTEGER NOT NULL,xp INTEGER NOT NULL,known_xp INTEGER NOT NULL,PRIMARY KEY(day,mode,map,role,cycle)) WITHOUT ROWID;
CREATE TABLE daily_extra(day INTEGER,mode INTEGER,map INTEGER,role INTEGER,cycle TEXT,metric TEXT,bucket TEXT,observations INTEGER NOT NULL,value INTEGER NOT NULL,PRIMARY KEY(day,mode,map,role,cycle,metric,bucket)) WITHOUT ROWID;
CREATE TABLE extra_privacy(kind TEXT,first_day INTEGER,last_day INTEGER,mode INTEGER,map INTEGER,role INTEGER,cycle TEXT,metric TEXT,bucket TEXT,n INTEGER NOT NULL,max_observations INTEGER NOT NULL,total_observations INTEGER NOT NULL,max_value INTEGER NOT NULL,total_value INTEGER NOT NULL,PRIMARY KEY(kind,first_day,last_day,mode,map,role,cycle,metric,bucket)) WITHOUT ROWID;
CREATE TABLE rank_hist(kind TEXT,first_day INTEGER,last_day INTEGER,mode INTEGER,map INTEGER,role INTEGER,cycle TEXT,metric TEXT,value INTEGER,installations INTEGER NOT NULL,PRIMARY KEY(kind,first_day,last_day,mode,map,role,cycle,metric,value)) WITHOUT ROWID;
";
const ACTIVITY: &str = "
CREATE TABLE erase_control(id INTEGER PRIMARY KEY CHECK(id=1),phase INTEGER NOT NULL CHECK(phase IN (1,2,3,4)),operation BLOB NOT NULL CHECK(length(operation)=16),base_serial INTEGER NOT NULL CHECK(base_serial>=0),base_digest BLOB NOT NULL CHECK(length(base_digest)=32),expected_facts INTEGER NOT NULL CHECK(expected_facts>=0 AND (phase=1 OR expected_facts=0)),subject_commit BLOB CHECK((phase=1 AND ((subject_commit IS NOT NULL AND length(subject_commit)=32) OR (subject_commit IS NULL AND expected_facts=0))) OR (phase<>1 AND subject_commit IS NULL)),scope_evidence TEXT CHECK((phase=1 AND scope_evidence IS NOT NULL AND length(scope_evidence)<=256) OR (phase<>1 AND scope_evidence IS NULL)));
CREATE TABLE registry_control(id INTEGER PRIMARY KEY CHECK(id=1),store_id BLOB NOT NULL CHECK(length(store_id)=16),seq INTEGER NOT NULL DEFAULT 0);
CREATE TABLE registrations(credential_id BLOB PRIMARY KEY,hash BLOB NOT NULL,first_day INTEGER NOT NULL,last_active INTEGER,last_upload INTEGER) WITHOUT ROWID;
CREATE TABLE activity_daily(day INTEGER PRIMARY KEY,new_registrations INTEGER NOT NULL CHECK(new_registrations BETWEEN 0 AND 1000),active_installations INTEGER NOT NULL,uploading_installations INTEGER NOT NULL);
-- Cumulative aggregate registration count and restore-day watermark only.
-- Neither is a lifetime capacity limit or an individual download history.
CREATE TABLE registration_guard(id INTEGER PRIMARY KEY CHECK(id=1),registrations_count INTEGER NOT NULL CHECK(registrations_count>=0),blocked_through INTEGER NOT NULL CHECK(blocked_through>=-1));
INSERT INTO registration_guard VALUES(1,0,-1);
-- Temporary one-time private contact proofs. Never a public data/read/delete API.
CREATE TABLE privacy_guard(id INTEGER PRIMARY KEY CHECK(id=1),invalid_through_ms INTEGER NOT NULL);
INSERT INTO privacy_guard VALUES(1,-1);
-- Short-lived, one-way anti-replay marker, not a retained registration or
-- permanent identifier; only while an erased old raid could still be accepted.
CREATE TABLE erased_credentials(tag BLOB PRIMARY KEY CHECK(length(tag)=32),until_day INTEGER NOT NULL CHECK(until_day>=0)) WITHOUT ROWID;
-- Opaque local terminal receipt only through the original case window.
CREATE TABLE erase_results(operation BLOB PRIMARY KEY CHECK(length(operation)=16),phase INTEGER NOT NULL CHECK(phase IN (2,3,4)),until_day INTEGER NOT NULL CHECK(until_day BETWEEN 0 AND 100000)) WITHOUT ROWID;
CREATE TABLE privacy_cases(case_id BLOB PRIMARY KEY CHECK(length(case_id)=16),challenge_hash BLOB UNIQUE NOT NULL CHECK(length(challenge_hash)=32),purpose TEXT NOT NULL CHECK(purpose IN ('review','correction','revoke','erase')),created_ms INTEGER NOT NULL,challenge_expires_ms INTEGER NOT NULL,credential_id BLOB CHECK(credential_id IS NULL OR length(credential_id)=16),confirmed_ms INTEGER,CHECK((credential_id IS NULL)=(confirmed_ms IS NULL))) WITHOUT ROWID;
";
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    version: u32,
    raids: Vec<Wire>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    id: String,
    revision: u64,
    day: i64,
    map: String,
    mode: Option<String>,
    role: Option<String>,
    outcome: Option<String>,
    duration_seconds: Option<u32>,
    in_party: Option<bool>,
    cycle_id: Option<String>,
    stats: Option<Stats>,
    quality: Option<Quality>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Period {
    kind: String,
    first: i64,
    last: i64,
}
#[derive(Clone)]
struct CycleSpec {
    id: String,
    first: i64,
    last: i64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Extra {
    metric: String,
    bucket: String,
    observations: i64,
    value: i64,
}
#[derive(Clone)]
struct Fact {
    mode: i64,
    map: i64,
    role: i64,
    cycle: String,
    cycle_first: i64,
    cycle_last: i64,
    outcome: i64,
    kills: Option<i64>,
    seconds: Option<i64>,
    xp: Option<i64>,
    extras: Vec<Extra>,
}
fn collect_extras(r: &Raid) -> Vec<Extra> {
    let mut m = std::collections::BTreeMap::<(String, String), (i64, i64)>::new();
    let mut add = |metric: &str, bucket: &str, value: u32, observations: i64| {
        let row = m.entry((metric.into(), bucket.into())).or_default();
        row.0 += observations;
        row.1 += i64::from(value);
    };
    // Preserve all accepted result categories (including unknown), not just
    // survived/killed. They form one complementary-suppressed distribution.
    add(
        "raid_outcome",
        r.outcome.as_deref().unwrap_or("unknown"),
        1,
        1,
    );
    for (metric, value) in [("in_party", r.in_party.map(u32::from))] {
        if let Some(v) = value {
            add(metric, "", v, 1);
        }
    }
    if let Some(s) = &r.stats {
        for (metric, value) in [
            ("shots", s.shots),
            ("hits", s.hits),
            ("damage", s.damage),
            ("armor_damage", s.armor_damage),
            ("fatal_hits", s.fatal_hits),
            ("accuracy_bp", s.accuracy_bp),
            ("meters", s.meters),
            ("headshots", s.headshots),
        ] {
            if let Some(v) = value {
                add(metric, "", v, 1);
            }
        }
        if let (Some(shots), Some(hits)) = (s.shots, s.hits)
            && shots > 0
        {
            add("accuracy_observed_shots", "", shots, 1);
            add("accuracy_observed_hits", "", hits, 1);
        }
        if let Some(level) = s.pmc_level {
            add("pmc_level", "", u32::from(level), 1);
            let band = format!(
                "{}-{}",
                (level - 1) / 10 * 10 + 1,
                ((level - 1) / 10 + 1) * 10
            );
            add("pmc_level_band", &band, 1, 1);
        }
        for (key, value) in &s.xp_parts {
            add("xp_part", key, *value, 1);
        }
        if r.outcome.as_deref() == Some("killed")
            && let Some(zone) = &s.fatal_hit
        {
            add("death_hit_zone", zone, 1, 1);
            add("death_hit_zone_known", "", 1, 1);
        }
        for v in &s.victims {
            add("victim_faction", &v.faction, v.count, 1);
        }
        for detail in &s.details {
            if let Some(w) = &detail.weapon {
                add("kill_weapon", w, 1, 1);
                add("kill_weapon_known", "", 1, 1);
            }
            if let Some(z) = &detail.hit {
                add("kill_hit_zone", z, 1, 1);
                add("kill_hit_zone_known", "", 1, 1);
            }
            if let Some(f) = &detail.faction {
                add("kill_faction", f, 1, 1);
            }
            if let Some(d) = detail.distance_dm {
                add("kill_distance_dm", "", d, 1);
            }
        }
    }
    if let Some(q) = &r.quality {
        add(
            "quality_duration_source",
            &q.duration_source.to_string(),
            1,
            1,
        );
        add("quality_app_major", &q.app[0].to_string(), 1, 1);
        if let Some(c) = &q.capture {
            add("quality_ocr_version", &c.ocr.to_string(), 1, 1);
            for (i, page) in c.pages.iter().enumerate() {
                add(&format!("quality_page_{i}"), &page.to_string(), 1, 1);
            }
            add("quality_unclassified", "", u32::from(c.unclassified), 1);
            add("quality_dropped", "", u32::from(c.dropped), 1);
            add("quality_rows", "", u32::from(c.rows), 1);
            if let Some(n) = c.expected {
                add("quality_expected", "", u32::from(n), 1);
            }
        }
    }
    m.into_iter()
        .map(|((metric, bucket), (observations, value))| Extra {
            metric,
            bucket,
            observations,
            value,
        })
        .collect()
}
const EXTRA_METRICS: &[&str] = &[
    "raid_outcome",
    "reconnects",
    "fast_reconnects",
    "screen_seconds",
    "preparation_seconds",
    "in_party",
    "shots",
    "hits",
    "damage",
    "armor_damage",
    "fatal_hits",
    "accuracy_bp",
    "meters",
    "ocr_seconds",
    "headshots",
    "health_centi",
    "fractures",
    "bodies",
    "safes",
    "weapons_looted",
    "mods",
    "gear",
    "accuracy_observed_shots",
    "accuracy_observed_hits",
    "pmc_level",
    "pmc_level_band",
    "xp_part",
    "death_hit_zone",
    "death_hit_zone_known",
    "victim_faction",
    "kill_weapon",
    "kill_weapon_known",
    "kill_hit_zone",
    "kill_hit_zone_known",
    "kill_faction",
    "kill_distance_dm",
    "kill_elapsed_seconds",
    "quality_duration_source",
    "quality_app_major",
    "quality_ocr_version",
    "quality_page_0",
    "quality_page_1",
    "quality_page_2",
    "quality_page_3",
    "quality_unclassified",
    "quality_dropped",
    "quality_rows",
    "quality_expected",
];
const LEVEL_BANDS: &[&str] = &[
    "1-10", "11-20", "21-30", "31-40", "41-50", "51-60", "61-70", "71-80", "81-90", "91-100",
];
fn bucket_catalog(metric: &str) -> Option<&'static [&'static str]> {
    static WEAPONS: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    match metric {
        "raid_outcome" => Some(OUTCOMES),
        "pmc_level_band" => Some(LEVEL_BANDS),
        "xp_part" => Some(XP_FIELDS),
        "death_hit_zone" | "kill_hit_zone" => Some(ZONES),
        "victim_faction" | "kill_faction" => Some(FACTIONS),
        "kill_weapon" => Some(
            WEAPONS
                .get_or_init(|| {
                    include_str!("../telemetry_weapons_v1.txt")
                        .lines()
                        .collect()
                })
                .as_slice(),
        ),
        _ => None,
    }
}
fn numeric_bucket_max(metric: &str) -> Option<u16> {
    match metric {
        "quality_duration_source" => Some(4),
        "quality_page_0" | "quality_page_1" | "quality_page_2" | "quality_page_3" => Some(3),
        "quality_ocr_version" | "quality_app_major" => Some(u16::MAX),
        _ => None,
    }
}
// v1 ordinal order is immutable. A future catalog must introduce a new
// explicitly decoded schema version rather than reinterpret stored bytes.
const V1_CODEBOOK_SHA256: &str = "9ab28d49e40e7619070bd1b5673e5aa16db1ef714d5bbc5b2f404076578b49fa";
fn codebook_digest() -> [u8; 32] {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for metric in EXTRA_METRICS {
        digest.update(metric.as_bytes());
        digest.update(&[0]);
        if let Some(cat) = bucket_catalog(metric) {
            digest.update(b"catalog\0");
            for code in cat {
                digest.update(code.as_bytes());
                digest.update(&[0]);
            }
        } else if let Some(max) = numeric_bucket_max(metric) {
            digest.update(b"numeric\0");
            digest.update(&max.to_le_bytes());
        } else {
            digest.update(b"scalar\0");
        }
        digest.update(&[0xff]);
    }
    digest.finish().as_ref().try_into().unwrap()
}
fn codebook_verified() -> bool {
    static VERIFIED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VERIFIED.get_or_init(|| hex::<32>(V1_CODEBOOK_SHA256) == Some(codebook_digest()))
}
fn bucket_encode(metric: &str, bucket: &str) -> Option<u16> {
    if let Some(catalog) = bucket_catalog(metric) {
        return u16::try_from(catalog.iter().position(|x| *x == bucket)? + 1).ok();
    }
    if let Some(max) = numeric_bucket_max(metric) {
        let n = bucket.parse::<u16>().ok()?;
        return (n <= max).then_some(n);
    }
    bucket.is_empty().then_some(0)
}
fn bucket_decode(metric: &str, code: u16) -> Option<String> {
    if let Some(catalog) = bucket_catalog(metric) {
        return Some(catalog.get(usize::from(code.checked_sub(1)?))?.to_string());
    }
    if let Some(max) = numeric_bucket_max(metric) {
        return (code <= max).then(|| code.to_string());
    }
    (code == 0).then(String::new)
}
fn put_var(mut n: u32, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push((n as u8 & 0x7f) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}
fn take_var(b: &[u8], i: &mut usize) -> Option<u32> {
    let mut n = 0u32;
    for shift in [0, 7, 14, 21, 28] {
        let v = *b.get(*i)?;
        *i += 1;
        if shift == 28 && v > 15 {
            return None;
        }
        n |= u32::from(v & 0x7f) << shift;
        if v & 0x80 == 0 {
            return Some(n);
        }
    }
    None
}
fn pack_extras(extras: &[Extra]) -> R<Vec<u8>> {
    if !codebook_verified() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if extras.len() > 1024 {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let mut result = vec![1];
    put_var(
        u32::try_from(extras.len()).map_err(unavailable)?,
        &mut result,
    );
    for e in extras {
        let metric = EXTRA_METRICS
            .iter()
            .position(|m| *m == e.metric)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let bucket = bucket_encode(&e.metric, &e.bucket).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let observations = u32::try_from(e.observations).map_err(unavailable)?;
        let value = u32::try_from(e.value).map_err(unavailable)?;
        if observations == 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        put_var(metric as u32, &mut result);
        put_var(u32::from(bucket), &mut result);
        put_var(observations, &mut result);
        put_var(value, &mut result);
    }
    Ok(result)
}
fn unpack_extras(b: &[u8]) -> Option<Vec<Extra>> {
    if !codebook_verified() {
        return None;
    }
    if b.first() != Some(&1) {
        return None;
    }
    let mut i = 1;
    let n = usize::try_from(take_var(b, &mut i)?).ok()?;
    if n > 1024 {
        return None;
    }
    let mut result = Vec::with_capacity(n);
    let mut seen = HashSet::new();
    for _ in 0..n {
        let m = take_var(b, &mut i)?;
        let c = u16::try_from(take_var(b, &mut i)?).ok()?;
        if !seen.insert((m, c)) {
            return None;
        }
        let metric = *EXTRA_METRICS.get(m as usize)?;
        let bucket = bucket_decode(metric, c)?;
        let observations = i64::from(take_var(b, &mut i)?);
        if observations == 0 {
            return None;
        }
        let value = i64::from(take_var(b, &mut i)?);
        result.push(Extra {
            metric: metric.into(),
            bucket,
            observations,
            value,
        });
    }
    (i == b.len()).then_some(result)
}
fn row_extras(b: Vec<u8>, index: usize) -> rusqlite::Result<Vec<Extra>> {
    unpack_extras(&b).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Blob,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid v3 metric blob",
            )),
        )
    })
}
fn day_period(day: i64) -> Period {
    Period {
        kind: "day".into(),
        first: day,
        last: day,
    }
}
fn week_period(day: i64) -> Period {
    let monday = day - (day + 3).rem_euclid(7);
    Period {
        kind: "week".into(),
        first: monday,
        last: monday + 6,
    }
}
fn verified_period_key(tx: &Transaction<'_>, p: &Period) -> R<[u8; 32]> {
    let (secret,digest):([u8;32],[u8;32])=tx.query_row("SELECT secret,key_digest FROM period_keys WHERE kind=?1 AND first_day=?2 AND last_day=?3",params![p.kind,p.first,p.last],|r|Ok((r.get(0)?,r.get(1)?))).map_err(unavailable)?;
    if ring::digest::digest(&ring::digest::SHA256, &secret).as_ref() != digest.as_slice() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(secret)
}
struct PhaseFact<'a> {
    mode: i64,
    map: i64,
    role: i64,
    cycle: &'a str,
    outcome: i64,
    kills: Option<i64>,
    seconds: Option<i64>,
    xp: Option<i64>,
    encoded: &'a [u8],
}
fn phase_tag(key: &[u8; 32], slot: &[u8; 32], day: i64, f: PhaseFact<'_>) -> [u8; 16] {
    // Detect accidental stored-slot or normalized-fact corruption at seal,
    // even if the client never retries/corrects. Keys and tags expire with
    // their respective period; no permanent identifier or client ID.
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut ctx = hmac::Context::with_key(&key);
    ctx.update(b"tarkov-v3-contribution-v1");
    ctx.update(slot);
    for v in [day, f.mode, f.map, f.role, f.outcome] {
        ctx.update(&v.to_le_bytes());
    }
    ctx.update(&(f.cycle.len() as u64).to_le_bytes());
    ctx.update(f.cycle.as_bytes());
    for v in [f.kills, f.seconds, f.xp] {
        match v {
            Some(n) => {
                ctx.update(&[1]);
                ctx.update(&n.to_le_bytes());
            }
            None => ctx.update(&[0]),
        }
    }
    ctx.update(&(f.encoded.len() as u64).to_le_bytes());
    ctx.update(f.encoded);
    ctx.sign().as_ref()[..16].try_into().unwrap()
}
fn cohort_slot(tx: &Transaction<'_>, p: &Period, c: Credential) -> R<[u8; 32]> {
    let closed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM closed_periods WHERE kind=?1 AND first_day=?2 AND last_day=?3)",params![p.kind,p.first,p.last],|r|r.get(0)).map_err(unavailable)?;
    if closed {
        return Err(StatusCode::GONE);
    }
    let key:Option<([u8;32],[u8;32])>=tx.query_row("SELECT secret,key_digest FROM period_keys WHERE kind=?1 AND first_day=?2 AND last_day=?3",params![p.kind,p.first,p.last],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(unavailable)?;
    let key = if let Some((key, digest)) = key {
        if ring::digest::digest(&ring::digest::SHA256, &key).as_ref() != digest.as_slice() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        key
    } else {
        // Never create a new pseudonym lineage if any earlier fact/quota
        // for the same period exists. Missing key is corruption, not fresh state.
        let used:bool=match p.kind.as_str(){
            "day"=>tx.query_row("SELECT EXISTS(SELECT 1 FROM staged_events WHERE day=?1)",[p.first],|r|r.get(0)),
            "week"=>tx.query_row("SELECT EXISTS(SELECT 1 FROM staged_events WHERE day-((day+3)%7)=?1 UNION ALL SELECT 1 FROM week_pending WHERE day-((day+3)%7)=?1)",[p.first],|r|r.get(0)),
            "quota"=>tx.query_row("SELECT EXISTS(SELECT 1 FROM receipt_quota WHERE day=?1)",[p.first],|r|r.get(0)),
            _=>return Err(StatusCode::SERVICE_UNAVAILABLE),
        }.map_err(unavailable)?;
        if used {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let mut key = [0u8; 32];
        SystemRandom::new().fill(&mut key).map_err(unavailable)?;
        let digest = ring::digest::digest(&ring::digest::SHA256, &key);
        tx.execute(
            "INSERT INTO period_keys VALUES(?1,?2,?3,?4,?5)",
            params![p.kind, p.first, p.last, key.as_slice(), digest.as_ref()],
        )
        .map_err(unavailable)?;
        key
    };
    let mac = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &key), &c.id);
    mac.as_ref().try_into().map_err(unavailable)
}
#[allow(clippy::type_complexity)]
fn normalize(w: Wire, today: i64, cycles: &[CycleSpec]) -> R<([u8; 32], i64, i64, [u8; 32], Fact)> {
    if w.day < today - GRACE {
        return Err(StatusCode::GONE);
    }
    if w.day > today
        || w.day < 0
        || w.duration_seconds.is_some_and(|x| x > 86400)
        || w.revision == 0
        || w.revision > i64::MAX as u64
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let fp: [u8; 32] = Sha256::digest(serde_json::to_vec(&w).map_err(invalid)?).into();
    let unknown_map = w.map == "unknown";
    let day = w.day;
    let revision = w.revision;
    if w.quality
        .as_ref()
        .is_some_and(|q| q.duration_seconds != w.duration_seconds)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let duration = w.duration_seconds;
    let cycle_id = w.cycle_id.clone();
    let mut legacy = Raid {
        id: w.id,
        revision,
        map: if unknown_map { "customs".into() } else { w.map },
        mode: w.mode,
        started_at: day.checked_mul(DAY).ok_or(StatusCode::BAD_REQUEST)?,
        ended_at: None,
        estimated_end: None,
        reconnects: 0,
        fast_reconnects: 0,
        outcome: w.outcome,
        role: w.role,
        screen_seconds: None,
        preparation: None,
        in_party: w.in_party,
        stats: w.stats,
        quality: w.quality,
    };
    let (id, mut map, mut mode) = validate(
        &legacy,
        today
            .checked_mul(DAY)
            .and_then(|n| n.checked_add(DAY - 1))
            .ok_or(StatusCode::BAD_REQUEST)?,
    )?;
    if unknown_map {
        map = -1;
    }
    if mode == 0 {
        mode = -1;
    }
    let mut matched = cycles.iter().filter(|c| c.first <= day && day <= c.last);
    let cycle = if mode == 3 {
        if let Some(id) = cycle_id.as_deref() {
            Some(
                cycles
                    .iter()
                    .find(|c| c.id == id && c.first <= day && day <= c.last)
                    .ok_or(StatusCode::BAD_REQUEST)?,
            )
        } else {
            let first = matched.next();
            if matched.next().is_none() {
                first
            } else {
                None
            }
        }
    } else {
        if cycle_id.is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        None
    };
    filter_ocr(&mut legacy);
    let role = legacy
        .role
        .as_deref()
        .and_then(|x| pos(ROLES, x))
        .unwrap_or(-1);
    let outcome = legacy
        .outcome
        .as_deref()
        .filter(|x| *x != "unknown")
        .and_then(|x| pos(OUTCOMES, x))
        .unwrap_or(-1);
    let stats = legacy.stats.as_ref();
    let f = Fact {
        mode,
        map,
        role,
        cycle: cycle.map(|c| c.id.clone()).unwrap_or_default(),
        cycle_first: cycle.map(|c| c.first).unwrap_or(0),
        cycle_last: cycle.map(|c| c.last).unwrap_or(0),
        outcome,
        kills: stats.and_then(|s| s.kills).map(i64::from),
        seconds: duration.map(i64::from),
        xp: stats.and_then(|s| s.xp).map(i64::from),
        extras: collect_extras(&legacy),
    };
    Ok((id, day, i64::try_from(revision).map_err(invalid)?, fp, f))
}
fn weighted(f: &Fact, sign: i64) -> [i64; 9] {
    [
        sign,
        i64::from(f.outcome > 0) * sign,
        i64::from(f.outcome == 1) * sign,
        i64::from(f.outcome == 2) * sign,
        f.kills.unwrap_or(0) * sign,
        i64::from(f.kills.is_some()) * sign,
        f.seconds.unwrap_or(0) * sign,
        i64::from(f.seconds.is_some()) * sign,
        f.xp.unwrap_or(0) * sign,
    ]
}
const DELTA: &str = "raids=raids+excluded.raids,known_outcome=known_outcome+excluded.known_outcome,survived=survived+excluded.survived,killed=killed+excluded.killed,kills=kills+excluded.kills,known_kills=known_kills+excluded.known_kills,seconds=seconds+excluded.seconds,known_seconds=known_seconds+excluded.known_seconds,xp=xp+excluded.xp,known_xp=known_xp+excluded.known_xp";
fn adjust_extra(tx: &Transaction<'_>, day: i64, f: &Fact, sign: i64) -> R<()> {
    if f.extras.is_empty() {
        return Ok(());
    }
    for x in &f.extras {
        tx.execute("INSERT INTO daily_extra VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(day,mode,map,role,cycle,metric,bucket) DO UPDATE SET observations=observations+excluded.observations,value=value+excluded.value",params![day,f.mode,f.map,f.role,f.cycle,x.metric,x.bucket,x.observations*sign,x.value*sign]).map_err(unavailable)?;
        if sign < 0 {
            tx.execute("DELETE FROM daily_extra WHERE day=?1 AND mode=?2 AND map=?3 AND role=?4 AND cycle=?5 AND metric=?6 AND bucket=?7 AND observations=0",params![day,f.mode,f.map,f.role,f.cycle,x.metric,x.bucket]).map_err(unavailable)?;
        }
    }
    Ok(())
}
fn adjust(tx: &Transaction<'_>, day: i64, f: &Fact, sign: i64) -> R<()> {
    adjust_extra(tx, day, f, sign)?;
    let d = weighted(f, sign);
    let known_xp = i64::from(f.xp.is_some()) * sign;
    tx.execute(&format!("INSERT INTO daily_totals VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15) ON CONFLICT(day,mode,map,role,cycle) DO UPDATE SET {DELTA}"),params![day,f.mode,f.map,f.role,f.cycle,d[0],d[1],d[2],d[3],d[4],d[5],d[6],d[7],d[8],known_xp]).map_err(unavailable)?;
    if sign < 0 {
        tx.execute("DELETE FROM daily_totals WHERE day=?1 AND raids=0", [day])
            .map_err(unavailable)?;
    }
    Ok(())
}
pub(super) fn receipt_guard_state(db: &Connection) -> R<(i64, i64)> {
    let (floor, blocked): (i64, i64) = db
        .query_row(
            "SELECT day_floor,blocked_through FROM receipt_guard WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(unavailable)?;
    if floor < -1 || blocked < -1 || blocked > floor {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let future: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM receipt_totals WHERE day>?1) OR EXISTS(SELECT 1 FROM receipt_quota WHERE day>?1)", [floor], |r| r.get(0)).map_err(unavailable)?;
    if future {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok((floor, blocked))
}
#[cfg(test)]
fn submit(
    db: &mut Connection,
    c: Credential,
    packet: Packet,
    today: i64,
    cycles: &[CycleSpec],
) -> R<()> {
    submit_with_policy(db, c, packet, today, cycles, QuotaPolicy::maximum())
}
#[allow(deprecated)]
fn submit_with_policy(
    db: &mut Connection,
    c: Credential,
    packet: Packet,
    today: i64,
    cycles: &[CycleSpec],
    policy: QuotaPolicy,
) -> R<()> {
    if packet.version != 3 || packet.raids.is_empty() || packet.raids.len() > 100 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let sealed: i64 = tx
        .query_row("SELECT day FROM sealed_watermark WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(unavailable)?;
    let (floor, blocked) = receipt_guard_state(&tx)?;
    if today < floor || today < 0 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut seen = HashSet::new();
    let quota = cohort_slot(
        &tx,
        &Period {
            kind: "quota".into(),
            first: today,
            last: today,
        },
        c,
    )?;
    let token_count: i64 = tx
        .query_row(
            "SELECT coalesce((SELECT accepted FROM receipt_quota WHERE day=?1 AND slot=?2),0)",
            params![today, quota.as_slice()],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    let (accepted, global_new, global_corrections, erased_accepted): (i64, i64, i64, i64) = tx
        .query_row(
            "SELECT accepted,new_raids,corrections,erased_accepted FROM receipt_totals WHERE day=?1",
            [today],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?,r.get(3)?)),
        )
        .optional()
        .map_err(unavailable)?
        .unwrap_or((0, 0, 0,0));
    let quota_sum: i64 = tx
        .query_row(
            "SELECT coalesce(sum(accepted),0) FROM receipt_quota WHERE day=?1",
            [today],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    if !(0..=PILOT_PER_KEY_RECEIPTS).contains(&token_count)
        || !(0..=MAX_DAILY_NEW_RAIDS).contains(&global_new)
        || !(0..=MAX_DAILY_CORRECTIONS).contains(&global_corrections)
        || accepted != global_new + global_corrections
        || erased_accepted < 0
        || erased_accepted > accepted
        || quota_sum.checked_add(erased_accepted) != Some(accepted)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let remaining = PILOT_PER_KEY_RECEIPTS - token_count;
    let mut changed = 0i64;
    let mut new_raids = 0i64;
    let mut corrections = 0i64;
    let mut extra_work = 0usize;
    for w in packet.raids {
        let (id, day, revision, fp, f) = normalize(w, today, cycles)?;
        if day <= sealed {
            return Err(StatusCode::GONE);
        }
        if !f.cycle.is_empty() {
            if crate::config::canonical_cycle(&f.cycle).is_none() || f.cycle_first > f.cycle_last {
                return Err(StatusCode::BAD_REQUEST);
            }
            tx.execute(
                "INSERT OR IGNORE INTO cycle_bounds VALUES(?1,?2,?3)",
                params![f.cycle, f.cycle_first, f.cycle_last],
            )
            .map_err(unavailable)?;
            let known: (i64, i64) = tx
                .query_row(
                    "SELECT first_day,last_day FROM cycle_bounds WHERE id=?1",
                    [&f.cycle],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(unavailable)?;
            if known != (f.cycle_first, f.cycle_last) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        if !seen.insert(id) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let slot = cohort_slot(&tx, &day_period(day), c)?;
        let week_slot = cohort_slot(&tx, &week_period(day), c)?;
        let old=tx.query_row("SELECT day,day_slot,revision,fingerprint,mode,map,role,cycle,cycle_first,cycle_last,outcome,kills,seconds,xp,extras,week_slot,day_tag,week_tag FROM staged_events WHERE event_id=?1",[id.as_slice()],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,[u8;32]>(1)?,r.get::<_,i64>(2)?,r.get::<_,[u8;32]>(3)?,Fact{mode:r.get(4)?,map:r.get(5)?,role:r.get(6)?,cycle:r.get(7)?,cycle_first:r.get(8)?,cycle_last:r.get(9)?,outcome:r.get(10)?,kills:r.get(11)?,seconds:r.get(12)?,xp:r.get(13)?,extras:row_extras(r.get(14)?,14)?},r.get::<_,[u8;32]>(15)?,r.get::<_,[u8;16]>(16)?,r.get::<_,[u8;16]>(17)?,r.get::<_,Vec<u8>>(14)?))).optional().map_err(unavailable)?;
        if let Some((
            old_day,
            owner,
            rev,
            old_fp,
            old_fact,
            old_week,
            old_day_tag,
            old_week_tag,
            old_encoded,
        )) = old
        {
            if old_day != day {
                return Err(StatusCode::CONFLICT);
            }
            if ring::constant_time::verify_slices_are_equal(&owner, &slot).is_err() {
                return Err(StatusCode::UNAUTHORIZED);
            }
            if ring::constant_time::verify_slices_are_equal(&old_week, &week_slot).is_err() {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let phase = || PhaseFact {
                mode: old_fact.mode,
                map: old_fact.map,
                role: old_fact.role,
                cycle: &old_fact.cycle,
                outcome: old_fact.outcome,
                kills: old_fact.kills,
                seconds: old_fact.seconds,
                xp: old_fact.xp,
                encoded: &old_encoded,
            };
            let day_expected = phase_tag(
                &verified_period_key(&tx, &day_period(day))?,
                &slot,
                day,
                phase(),
            );
            let week_expected = phase_tag(
                &verified_period_key(&tx, &week_period(day))?,
                &week_slot,
                day,
                phase(),
            );
            if ring::constant_time::verify_slices_are_equal(&old_day_tag, &day_expected).is_err()
                || ring::constant_time::verify_slices_are_equal(&old_week_tag, &week_expected)
                    .is_err()
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            if rev > revision {
                continue;
            }
            if rev == revision {
                if old_fp == fp {
                    continue;
                }
                return Err(StatusCode::CONFLICT);
            }
            if !old_fact.cycle.is_empty() && old_fact.cycle != f.cycle {
                return Err(StatusCode::CONFLICT);
            }
            if today <= blocked
                || changed >= remaining
                || global_corrections + corrections >= policy.corrections
            {
                return Err(StatusCode::TOO_MANY_REQUESTS);
            }
            corrections += 1;
            extra_work = extra_work.saturating_add(old_fact.extras.len());
            if extra_work > 1024 {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            adjust(&tx, day, &old_fact, -1)?;
        } else {
            if today <= blocked
                || changed >= remaining
                || global_new + new_raids >= policy.new_raids
            {
                return Err(StatusCode::TOO_MANY_REQUESTS);
            }
            new_raids += 1;
            let individual: i64 = tx
                .query_row(
                    "SELECT count(*) FROM staged_events WHERE day=?1 AND day_slot=?2",
                    params![day, slot.as_slice()],
                    |r| r.get(0),
                )
                .map_err(unavailable)?;
            if individual >= 512 {
                return Err(StatusCode::UNPROCESSABLE_ENTITY);
            }
        }
        extra_work = extra_work.saturating_add(f.extras.len());
        if extra_work > 1024 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        adjust(&tx, day, &f, 1)?;
        changed += 1;
        let encoded = pack_extras(&f.extras)?;
        let phase = || PhaseFact {
            mode: f.mode,
            map: f.map,
            role: f.role,
            cycle: &f.cycle,
            outcome: f.outcome,
            kills: f.kills,
            seconds: f.seconds,
            xp: f.xp,
            encoded: &encoded,
        };
        let day_tag = phase_tag(
            &verified_period_key(&tx, &day_period(day))?,
            &slot,
            day,
            phase(),
        );
        let week_tag = phase_tag(
            &verified_period_key(&tx, &week_period(day))?,
            &week_slot,
            day,
            phase(),
        );
        tx.execute("INSERT OR REPLACE INTO staged_events VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)",params![id.as_slice(),day,slot.as_slice(),revision,fp.as_slice(),f.mode,f.map,f.role,f.cycle,f.cycle_first,f.cycle_last,f.outcome,f.kills,f.seconds,f.xp,encoded,week_slot.as_slice(),day_tag.as_slice(),week_tag.as_slice()]).map_err(unavailable)?;
    }
    if changed > 0 {
        tx.execute("UPDATE continuity SET seq=seq+?1 WHERE id=1", [changed])
            .map_err(unavailable)?;
        tx.execute("INSERT INTO receipt_quota VALUES(?1,?2,?3) ON CONFLICT(day,slot) DO UPDATE SET accepted=accepted+excluded.accepted",params![today,quota.as_slice(),changed]).map_err(unavailable)?;
        tx.execute("INSERT INTO receipt_totals(day,accepted,new_raids,corrections) VALUES(?1,?2,?3,?4) ON CONFLICT(day) DO UPDATE SET accepted=accepted+excluded.accepted,new_raids=new_raids+excluded.new_raids,corrections=corrections+excluded.corrections",params![today,changed,new_raids,corrections]).map_err(unavailable)?;
    }
    if today > floor {
        tx.execute("UPDATE receipt_guard SET day_floor=?1 WHERE id=1", [today])
            .map_err(unavailable)?;
        if changed == 0 {
            tx.execute("UPDATE continuity SET seq=seq+1 WHERE id=1", [])
                .map_err(unavailable)?;
        }
    }
    tx.commit().map_err(unavailable)
}
type SlotCore = std::collections::BTreeMap<Scope, [i64; 10]>;
type SlotExtras = std::collections::BTreeMap<(Scope, String, String), (i64, i64)>;
fn flush_sealed_slot(
    tx: &Transaction<'_>,
    p: &Period,
    core: &mut SlotCore,
    extra: &mut SlotExtras,
) -> R<()> {
    // Bounded per-installation memory; SQL stores only aggregate candidate
    // counters, never a persisted per-slot/per-field cross product.
    let mut privacy=tx.prepare_cached("INSERT INTO privacy_counts VALUES(?1,?2,?3,?4,?5,?6,?7,1,?8,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18) ON CONFLICT(kind,first_day,last_day,mode,map,role,cycle) DO UPDATE SET n=n+1,largest_raids=max(largest_raids,excluded.largest_raids),total_raids=total_raids+excluded.total_raids,out_n=out_n+excluded.out_n,max_out=max(max_out,excluded.max_out),max_surv=max(max_surv,excluded.max_surv),max_killed=max(max_killed,excluded.max_killed),kills_n=kills_n+excluded.kills_n,max_kills=max(max_kills,excluded.max_kills),sec_n=sec_n+excluded.sec_n,max_sec=max(max_sec,excluded.max_sec),xp_n=xp_n+excluded.xp_n,max_xp=max(max_xp,excluded.max_xp)").map_err(unavailable)?;
    let mut rank=tx.prepare_cached("INSERT INTO rank_hist VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,1) ON CONFLICT(kind,first_day,last_day,mode,map,role,cycle,metric,value) DO UPDATE SET installations=installations+1").map_err(unavailable)?;
    for ((mode, map, role, cycle), d) in std::mem::take(core) {
        privacy
            .execute(params![
                p.kind,
                p.first,
                p.last,
                mode,
                map,
                role,
                cycle,
                d[0],
                i64::from(d[1] > 0),
                d[1],
                d[2],
                d[3],
                i64::from(d[5] > 0),
                d[4],
                i64::from(d[7] > 0),
                d[6],
                i64::from(d[9] > 0),
                d[8]
            ])
            .map_err(unavailable)?;
        for (metric, value, complete) in [
            ("raids", d[0], true),
            ("kills", d[4], d[5] == d[0]),
            ("seconds", d[6], d[7] == d[0]),
            ("xp", d[8], d[9] == d[0]),
        ] {
            if complete {
                rank.execute(params![
                    p.kind, p.first, p.last, mode, map, role, cycle, metric, value
                ])
                .map_err(unavailable)?;
            }
        }
    }
    let mut ep=tx.prepare_cached("INSERT INTO extra_privacy VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,1,?10,?10,?11,?11) ON CONFLICT(kind,first_day,last_day,mode,map,role,cycle,metric,bucket) DO UPDATE SET n=n+1,max_observations=max(max_observations,excluded.max_observations),total_observations=total_observations+excluded.total_observations,max_value=max(max_value,excluded.max_value),total_value=total_value+excluded.total_value").map_err(unavailable)?;
    for (((mode, map, role, cycle), metric, bucket), (obs, val)) in std::mem::take(extra) {
        ep.execute(params![
            p.kind, p.first, p.last, mode, map, role, cycle, metric, bucket, obs, val
        ])
        .map_err(unavailable)?;
    }
    Ok(())
}
const DAY_SCAN: &str = "SELECT day_slot AS slot,mode,map,role,cycle,outcome,kills,seconds,xp,extras,day,day_tag AS tag FROM staged_events WHERE day=?1 ORDER BY slot";
const WEEK_SCAN: &str = "SELECT week_slot AS slot,mode,map,role,cycle,outcome,kills,seconds,xp,extras,day,week_tag AS tag FROM staged_events WHERE day-((day+3)%7)=?1 UNION ALL SELECT slot,mode,map,role,cycle,outcome,kills,seconds,xp,extras,day,week_tag AS tag FROM week_pending WHERE day-((day+3)%7)=?1 ORDER BY slot";
fn materialize_period(tx: &Transaction<'_>, p: &Period) -> R<i64> {
    let key = verified_period_key(tx, p)?;
    // At seal time, stream complete contributions ordered by one period slot.
    // The slot is not written to any per-aggregate row. The weekly carry
    // contains no event ID, revision, fingerprint or day slot.
    let sql = match p.kind.as_str() {
        "day" => DAY_SCAN,
        "week" => WEEK_SCAN,
        _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
    };
    materialize_rows(tx, p, &key, sql)
}
#[allow(deprecated)]
fn materialize_rows(tx: &Transaction<'_>, p: &Period, key: &[u8; 32], sql: &str) -> R<i64> {
    let mut st = tx.prepare(sql).map_err(unavailable)?;
    let mut rows = st.query([p.first]).map_err(unavailable)?;
    let mut prior = None::<[u8; 32]>;
    let mut facts = 0i64;
    let mut core = SlotCore::new();
    let mut extra = SlotExtras::new();
    while let Some(r) = rows.next().map_err(unavailable)? {
        facts += 1;
        let slot: [u8; 32] = r.get(0).map_err(unavailable)?;
        if prior.is_some_and(|x| x != slot) {
            flush_sealed_slot(tx, p, &mut core, &mut extra)?;
        }
        prior = Some(slot);
        let mode: i64 = r.get(1).map_err(unavailable)?;
        let map: i64 = r.get(2).map_err(unavailable)?;
        let role: i64 = r.get(3).map_err(unavailable)?;
        let cycle: String = r.get(4).map_err(unavailable)?;
        let outcome: i64 = r.get(5).map_err(unavailable)?;
        let kills: Option<i64> = r.get(6).map_err(unavailable)?;
        let seconds: Option<i64> = r.get(7).map_err(unavailable)?;
        let xp: Option<i64> = r.get(8).map_err(unavailable)?;
        let encoded: Vec<u8> = r.get(9).map_err(unavailable)?;
        let day: i64 = r.get(10).map_err(unavailable)?;
        let stored: [u8; 16] = r.get(11).map_err(unavailable)?;
        let expected = phase_tag(
            key,
            &slot,
            day,
            PhaseFact {
                mode,
                map,
                role,
                cycle: &cycle,
                outcome,
                kills,
                seconds,
                xp,
                encoded: &encoded,
            },
        );
        if ring::constant_time::verify_slices_are_equal(&stored, &expected).is_err() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let extras = row_extras(encoded, 9).map_err(unavailable)?;
        let d = [
            1,
            i64::from(outcome > 0),
            i64::from(outcome == 1),
            i64::from(outcome == 2),
            kills.unwrap_or(0),
            i64::from(kills.is_some()),
            seconds.unwrap_or(0),
            i64::from(seconds.is_some()),
            xp.unwrap_or(0),
            i64::from(xp.is_some()),
        ];
        for scope in [
            (mode, map, role, cycle.clone()),
            (mode, 0, 0, cycle.clone()),
            (0, 0, 0, String::new()),
        ] {
            let target = core.entry(scope.clone()).or_default();
            for (to, from) in target.iter_mut().zip(d) {
                *to += from;
            }
            for e in &extras {
                let target = extra
                    .entry((scope.clone(), e.metric.clone(), e.bucket.clone()))
                    .or_default();
                target.0 += e.observations;
                target.1 += e.value;
            }
        }
    }
    flush_sealed_slot(tx, p, &mut core, &mut extra)?;
    Ok(facts)
}
fn period_evidence_digest(db: &Connection, p: &Period) -> R<[u8; 32]> {
    // At sealing, bind the *complete* raw daily and computed privacy/rank
    // candidate sets, including empty sets, until verified archive purge.
    // This detects reverse missing rows as corruption, not sparse policy.
    let mut h = ring::digest::Context::new(&ring::digest::SHA256);
    for (table, filter, order) in [
        (
            "daily_totals",
            "day BETWEEN ?2 AND ?3",
            "day,mode,map,role,cycle",
        ),
        (
            "daily_extra",
            "day BETWEEN ?2 AND ?3",
            "day,mode,map,role,cycle,metric,bucket",
        ),
        (
            "privacy_counts",
            "kind=?1 AND first_day=?2 AND last_day=?3",
            "kind,first_day,last_day,mode,map,role,cycle",
        ),
        (
            "extra_privacy",
            "kind=?1 AND first_day=?2 AND last_day=?3",
            "kind,first_day,last_day,mode,map,role,cycle,metric,bucket",
        ),
        (
            "rank_hist",
            "kind=?1 AND first_day=?2 AND last_day=?3",
            "kind,first_day,last_day,mode,map,role,cycle,metric,value",
        ),
    ] {
        h.update(table.as_bytes());
        h.update(&[0]);
        let mut st = db
            .prepare(&format!(
                "SELECT * FROM {table} WHERE {filter} ORDER BY {order}"
            ))
            .map_err(unavailable)?;
        let columns = st.column_count();
        let mut rows = st
            .query(params![p.kind, p.first, p.last])
            .map_err(unavailable)?;
        let mut n = 0u64;
        while let Some(r) = rows.next().map_err(unavailable)? {
            n += 1;
            h.update(&[0xfe]);
            for i in 0..columns {
                use rusqlite::types::ValueRef;
                match r.get_ref(i).map_err(unavailable)? {
                    ValueRef::Null => h.update(&[0]),
                    ValueRef::Integer(v) => {
                        h.update(&[1]);
                        h.update(&v.to_le_bytes());
                    }
                    ValueRef::Text(v) => {
                        h.update(&[2]);
                        h.update(&(v.len() as u64).to_le_bytes());
                        h.update(v);
                    }
                    ValueRef::Blob(v) => {
                        h.update(&[3]);
                        h.update(&(v.len() as u64).to_le_bytes());
                        h.update(v);
                    }
                    _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
                }
            }
        }
        h.update(&[0xff]);
        h.update(&n.to_le_bytes());
    }
    h.finish().as_ref().try_into().map_err(unavailable)
}
fn finalize(db: &mut Connection, today: i64) -> R<()> {
    db.pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    // A lost key must also stop the scheduled seal, even without a later
    // request. Distinct UTC days/weeks are bounded by the staging window.
    let orphan:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM (SELECT DISTINCT day FROM staged_events) d WHERE NOT EXISTS(SELECT 1 FROM period_keys k WHERE k.kind='day' AND k.first_day=d.day AND k.last_day=d.day)) OR EXISTS(SELECT 1 FROM (SELECT day-((day+3)%7) AS w FROM staged_events UNION SELECT day-((day+3)%7) AS w FROM week_pending) d WHERE NOT EXISTS(SELECT 1 FROM period_keys k WHERE k.kind='week' AND k.first_day=d.w AND k.last_day=d.w+6))",[],|r|r.get(0)).map_err(unavailable)?;
    if orphan {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // The permanent scalar floor prevents re-opening a receipt day after
    // cleanup or a backward wall-clock adjustment.
    let (floor, _) = receipt_guard_state(&tx)?;
    if today < floor {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if today > floor {
        tx.execute("UPDATE receipt_guard SET day_floor=?1 WHERE id=1", [today])
            .map_err(unavailable)?;
    }
    // Receipt quotas are needed only for the current UTC day. They are never
    // exported or mixed with period histograms.
    tx.execute("DELETE FROM receipt_quota WHERE day<?1", [today])
        .map_err(unavailable)?;
    tx.execute("DELETE FROM receipt_totals WHERE day<?1", [today])
        .map_err(unavailable)?;
    tx.execute(
        "DELETE FROM period_keys WHERE kind='quota' AND last_day<?1",
        [today],
    )
    .map_err(unavailable)?;
    let periods = {
        let mut s = tx
            .prepare("SELECT kind,first_day,last_day FROM period_keys WHERE kind<>'quota' AND last_day<?1")
            .map_err(unavailable)?;
        let rows = s
            .query_map([today - GRACE], |r| {
                Ok(Period {
                    kind: r.get(0)?,
                    first: r.get(1)?,
                    last: r.get(2)?,
                })
            })
            .map_err(unavailable)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(unavailable)?
    };
    for p in periods {
        // Temporary privacy summary has no cohort tokens. Its small-cell facts
        // are not themselves an anonymous archive. Export only the reviewed
        // coarsened partition, then purge candidates/temporary backups.
        let (secret,digest):([u8;32],[u8;32])=tx.query_row("SELECT secret,key_digest FROM period_keys WHERE kind=?1 AND first_day=?2 AND last_day=?3",params![p.kind,p.first,p.last],|r|Ok((r.get(0)?,r.get(1)?))).map_err(unavailable)?;
        if ring::digest::digest(&ring::digest::SHA256, &secret).as_ref() != digest.as_slice() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let facts = materialize_period(&tx, &p)?;
        let evidence = period_evidence_digest(&tx, &p)?;
        tx.execute(
            "INSERT INTO closed_periods VALUES(?1,?2,?3,?4,?5,?6)",
            params![p.kind, p.first, p.last, today, facts, evidence.as_slice()],
        )
        .map_err(unavailable)?;
        tx.execute(
            "DELETE FROM period_keys WHERE kind=?1 AND first_day=?2 AND last_day=?3",
            params![p.kind, p.first, p.last],
        )
        .map_err(unavailable)?;
    }
    // If the day seals before its week, move only the compact contribution
    // to the bounded weekly carry, then remove ID/fingerprint/day-slot in
    // the same transaction. Closed weeks expire independently.
    tx.execute("INSERT INTO week_pending SELECT day,week_slot,mode,map,role,cycle,outcome,kills,seconds,xp,extras,week_tag FROM staged_events WHERE day<?1 AND day+6-((day+3)%7)>=?1",[today-GRACE]).map_err(unavailable)?;
    tx.execute(
        "DELETE FROM week_pending WHERE day+6-((day+3)%7)<?1",
        [today - GRACE],
    )
    .map_err(unavailable)?;
    tx.execute("DELETE FROM staged_events WHERE day<?1", [today - GRACE])
        .map_err(unavailable)?;
    tx.execute(
        "UPDATE sealed_watermark SET day=max(day,?1) WHERE id=1",
        [today - GRACE - 1],
    )
    .map_err(unavailable)?;
    tx.execute(
        "UPDATE continuity SET seq=seq+1,maintenance_day=max(maintenance_day,?1) WHERE id=1",
        [today],
    )
    .map_err(unavailable)?;
    tx.commit().map_err(unavailable)?;
    // Core draft: after sealing, try to truncate the WAL, otherwise the
    // production privacy export must wait, never claim old key bytes erased.
    let mode: String = db
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .map_err(unavailable)?;
    if mode.eq_ignore_ascii_case("wal") {
        let busy: i64 = db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .map_err(unavailable)?;
        if busy != 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ok(())
}
// Expiry is independent of backup/receipt availability. Corrupt temporary
// period metadata must not retain expired identifiers indefinitely. If normal
// authenticated materialization fails and old rows/keys remain, discard only
// the expired temporary material, persist a sticky fault, and refuse archive
// publish/intake. Never delete existing durable anonymous archive files.
#[cfg(test)]
fn retention_pass(stage: &mut Connection, registry: &Connection, today: i64) -> R<()> {
    let registry_result = expire_inactive(registry, today);
    let stage_result = retention_stage(stage, today);
    let candidates = expire_stuck_candidates(stage, today);
    registry_result?;
    stage_result?;
    candidates
}
// Temporary exact aggregate candidates are not the reviewed anonymous
// archive. If the owner/receipt is unavailable for two UTC days past the
// week sealing deadline, discard only those unverified sparse rows/markers.
// Stay sticky closed; the already verified durable archive is never deleted.
pub(super) fn has_overdue_candidates(db: &Connection, today: i64) -> R<bool> {
    let cutoff = today - GRACE - 2;
    db.query_row("SELECT EXISTS(SELECT 1 FROM daily_totals WHERE day+6-((day+3)%7)<?1) OR EXISTS(SELECT 1 FROM daily_extra WHERE day+6-((day+3)%7)<?1) OR EXISTS(SELECT 1 FROM privacy_counts WHERE last_day+6-((last_day+3)%7)<?1) OR EXISTS(SELECT 1 FROM extra_privacy WHERE last_day+6-((last_day+3)%7)<?1) OR EXISTS(SELECT 1 FROM rank_hist WHERE last_day+6-((last_day+3)%7)<?1) OR EXISTS(SELECT 1 FROM closed_periods WHERE last_day+6-((last_day+3)%7)<?1)",[cutoff],|r|r.get(0)).map_err(unavailable)
}
fn expire_stuck_candidates(db: &mut Connection, today: i64) -> R<()> {
    db.pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let cutoff = today - GRACE - 2;
    let mut n = 0usize;
    for table in ["daily_totals", "daily_extra"] {
        n += tx
            .execute(
                &format!("DELETE FROM {table} WHERE day+6-((day+3)%7)<?1"),
                [cutoff],
            )
            .map_err(unavailable)?;
    }
    for table in [
        "privacy_counts",
        "extra_privacy",
        "rank_hist",
        "closed_periods",
    ] {
        n += tx
            .execute(
                &format!("DELETE FROM {table} WHERE last_day+6-((last_day+3)%7)<?1"),
                [cutoff],
            )
            .map_err(unavailable)?;
    }
    if n > 0 {
        tx.execute("UPDATE retention_fault SET fault=1 WHERE id=1", [])
            .map_err(unavailable)?;
        tx.execute("UPDATE continuity SET seq=seq+1 WHERE id=1", [])
            .map_err(unavailable)?;
        // A projection already created, inspected and bound to its exact
        // immutable file digest contains no linkable facts. Preserve only
        // that proof: an owner may already hold these bytes and sign after
        // a suspended transfer crosses the deadline. The sticky fault still
        // blocks new exports/intake. An unbound/incomplete proof cannot ACK.
        tx.execute("DELETE FROM archive_prepared WHERE typeof(file_digest)<>'blob' OR length(file_digest)<>32 OR typeof(logical_digest)<>'blob' OR length(logical_digest)<>32", [])
            .map_err(unavailable)?;
    }
    tx.commit().map_err(unavailable)?;
    checkpoint_secure(db)?;
    if n > 0 {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    } else {
        Ok(())
    }
}
#[test]
fn overdue_unmirrored_exact_candidates_expire_without_touching_verified_archive() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let day = 20818;
    let week_end = day + 6 - (day + 3) % 7;
    submit(
        &mut db,
        cred(1),
        packet(1, 1, day, "customs", Some(1)),
        day,
        &[],
    )
    .unwrap();
    finalize(&mut db, week_end + GRACE + 1).unwrap();
    assert_eq!(totals(&db).0, 1);
    // Up to 48 hours after week eligibility, retain candidate for backup.
    expire_stuck_candidates(&mut db, week_end + GRACE + 2).unwrap();
    assert!(!has_overdue_candidates(&db, week_end + GRACE + 2).unwrap());
    assert_eq!(totals(&db).0, 1);
    assert!(has_overdue_candidates(&db, week_end + GRACE + 3).unwrap());
    let rg = Connection::open_in_memory().unwrap();
    rg.execute_batch(ACTIVITY).unwrap();
    // Restore uses this same privacy pass, even across a midnight cutoff
    // inside the original 48-hour snapshot freshness window.
    assert!(retention_pass(&mut db, &rg, week_end + GRACE + 3).is_err());
    assert!(!has_overdue_candidates(&db, week_end + GRACE + 3).unwrap());
    assert_eq!(totals(&db).0, 0);
    assert!(require_retention_safe(&db).is_err());
    for table in [
        "daily_extra",
        "privacy_counts",
        "extra_privacy",
        "rank_hist",
        "closed_periods",
        "archive_prepared",
    ] {
        let n: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
    let cursor: i64 = db
        .query_row("SELECT closed_through FROM archive_control", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        cursor, -1,
        "expiry cannot manufacture a verified archive cursor"
    );
}
fn retention_stage(stage: &mut Connection, today: i64) -> R<()> {
    let marker = erase::expire_pending(stage, today, false);
    let sealed = finalize(stage, today);
    if sealed.is_err() {
        let tx = stage
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let n=tx.execute("DELETE FROM staged_events WHERE day<?1",[today-GRACE]).map_err(unavailable)?
            +tx.execute("DELETE FROM week_pending WHERE day+6-((day+3)%7)<?1",[today-GRACE]).map_err(unavailable)?
            +tx.execute("DELETE FROM receipt_quota WHERE day<?1",[today]).map_err(unavailable)?
            +tx.execute("DELETE FROM receipt_totals WHERE day<?1",[today]).map_err(unavailable)?
            +tx.execute("DELETE FROM period_keys WHERE (kind='quota' AND last_day<?1) OR (kind<>'quota' AND last_day<?2)",params![today,today-GRACE]).map_err(unavailable)?;
        if n > 0 {
            tx.execute("UPDATE retention_fault SET fault=1 WHERE id=1", [])
                .map_err(unavailable)?;
            tx.execute("UPDATE continuity SET seq=seq+1 WHERE id=1", [])
                .map_err(unavailable)?;
            tx.execute(
                "UPDATE sealed_watermark SET day=max(day,?1) WHERE id=1",
                [today - GRACE - 1],
            )
            .map_err(unavailable)?;
        }
        tx.commit().map_err(unavailable)?;
        checkpoint_secure(stage)?;
    }
    marker?;
    sealed
}
#[test]
fn raw_expiry_on_corrupt_period_is_sticky_and_registry_is_independent() {
    let mut stage = Connection::open_in_memory().unwrap();
    let mut registry = Connection::open_in_memory().unwrap();
    stage.execute_batch(STAGE).unwrap();
    registry.execute_batch(ACTIVITY).unwrap();
    registry
        .execute(
            "INSERT INTO registry_control VALUES(1,randomblob(16),0)",
            [],
        )
        .unwrap();
    let today = 20818;
    activity(&mut registry, cred(1), today - 100, true, false).unwrap();
    submit(
        &mut stage,
        cred(1),
        packet(1, 1, today - GRACE, "customs", Some(1)),
        today,
        &[],
    )
    .unwrap();
    submit(
        &mut stage,
        cred(2),
        packet(2, 1, today, "customs", Some(2)),
        today,
        &[],
    )
    .unwrap();
    stage
        .execute(
            "UPDATE period_keys SET secret=randomblob(32) WHERE kind='day' AND first_day=?1",
            [today - GRACE],
        )
        .unwrap();
    assert!(retention_pass(&mut stage, &registry, today + 1).is_err());
    let counts:(i64,i64,i64)=stage.query_row("SELECT (SELECT count(*) FROM staged_events WHERE day<?1),(SELECT count(*) FROM staged_events),(SELECT fault FROM retention_fault)",[today-GRACE+1],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(counts, (0, 1, 1));
    assert!(require_retention_safe(&stage).is_err());
    let n: i64 = registry
        .query_row("SELECT count(*) FROM registrations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    // Exact aggregate candidate is not represented as a successful durable
    // projection after this corruption; live gate remains sticky closed.
}
// Deliberately separate registry connection, has no events/cohort/tokens.
pub(super) fn pilot_registry_state(db: &Connection) -> R<(i64, i64)> {
    let (total, blocked_through): (i64, i64) = db
        .query_row(
            "SELECT registrations_count,blocked_through FROM registration_guard WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(unavailable)?;
    let (counted, lowest, highest): (i64,i64,i64) = db.query_row("SELECT coalesce(sum(new_registrations),0),coalesce(min(new_registrations),0),coalesce(max(new_registrations),0) FROM activity_daily", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(unavailable)?;
    let live: i64 = db
        .query_row("SELECT count(*) FROM registrations", [], |r| r.get(0))
        .map_err(unavailable)?;
    if total < 0
        || blocked_through < -1
        || counted != total
        || lowest < 0
        || highest > MAX_DAILY_REGISTRATIONS
        || live > total
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok((total, blocked_through))
}
fn last_activity_day(db: &Connection) -> R<i64> {
    db.query_row(
        "SELECT coalesce(max(day),-1) FROM activity_daily",
        [],
        |r| r.get(0),
    )
    .map_err(unavailable)
}
fn activity(
    registry: &mut Connection,
    c: Credential,
    today: i64,
    register: bool,
    upload: bool,
) -> R<()> {
    activity_with_policy(
        registry,
        c,
        today,
        register,
        upload,
        true,
        QuotaPolicy::maximum(),
    )
}
#[cfg(test)]
fn activity_with_enrollment(
    registry: &mut Connection,
    c: Credential,
    today: i64,
    register: bool,
    upload: bool,
    enrollment_allowed: bool,
) -> R<()> {
    activity_with_policy(
        registry,
        c,
        today,
        register,
        upload,
        enrollment_allowed,
        QuotaPolicy::maximum(),
    )
}
#[allow(deprecated)]
fn activity_with_policy(
    registry: &mut Connection,
    c: Credential,
    today: i64,
    register: bool,
    upload: bool,
    enrollment_allowed: bool,
    policy: QuotaPolicy,
) -> R<()> {
    let tx = registry
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let (total, blocked_through) = pilot_registry_state(&tx)?;
    if today < 0 || today < blocked_through || today < last_activity_day(&tx)? {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if erase::credential_retired(&tx, &c.id, today)? {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let old: Option<(Vec<u8>, Option<i64>, Option<i64>)> = tx
        .query_row(
            "SELECT hash,last_active,last_upload FROM registrations WHERE credential_id=?1",
            [c.id.as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(unavailable)?;
    let (new, active, uploader) = if let Some((hash, a, u)) = old {
        if hash.len() != 32 || ring::constant_time::verify_slices_are_equal(&hash, &c.hash).is_err()
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        (
            0,
            i64::from(a.is_none_or(|d| d < today)),
            i64::from(upload && u.is_none_or(|d| d < today)),
        )
    } else {
        if !register {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if !enrollment_allowed {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let today_count: i64 = tx
            .query_row(
                "SELECT coalesce((SELECT new_registrations FROM activity_daily WHERE day=?1),0)",
                [today],
                |r| r.get(0),
            )
            .map_err(unavailable)?;
        if today <= blocked_through || today_count >= policy.registrations {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        if total == i64::MAX || tx.execute("UPDATE registration_guard SET registrations_count=registrations_count+1 WHERE id=1 AND registrations_count=?1", [total]).map_err(unavailable)? != 1 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        tx.execute(
            "INSERT INTO registrations VALUES(?1,?2,?3,NULL,NULL)",
            params![c.id.as_slice(), c.hash.as_slice(), today],
        )
        .map_err(unavailable)?;
        (1, 1, i64::from(upload))
    };
    tx.execute("UPDATE registrations SET last_active=max(coalesce(last_active,?2),?2),last_upload=CASE WHEN ?3 THEN max(coalesce(last_upload,?2),?2) ELSE last_upload END WHERE credential_id=?1",params![c.id.as_slice(),today,upload]).map_err(unavailable)?;
    tx.execute("INSERT INTO activity_daily VALUES(?1,?2,?3,?4) ON CONFLICT(day) DO UPDATE SET new_registrations=new_registrations+excluded.new_registrations,active_installations=active_installations+excluded.active_installations,uploading_installations=uploading_installations+excluded.uploading_installations",params![today,new,active,uploader]).map_err(unavailable)?;
    if new != 0 || active != 0 || uploader != 0 {
        tx.execute("UPDATE registry_control SET seq=seq+1 WHERE id=1", [])
            .map_err(unavailable)?;
    }
    tx.commit().map_err(unavailable)
}
// Prototype projection copies final rows into a separate schema without any ID or key.
// A minimum cohort and bounded dominance are necessary privacy gates, not a
// proof of irreversibility. Export a single non-overlapping day OR week
// partition; sparse cells are broadened, never copied as exact long-lived rows.
// Real archive risk review, additional metrics and verified two-DB handoff required.
type Scope = (i64, i64, i64, String);
#[derive(Clone, Debug)]
struct Rollup {
    scope: Scope,
    sums: [i64; 10],
}
#[derive(Clone, Debug)]
struct Privacy {
    n: i64,
    largest: i64,
    total: i64,
    out_n: i64,
    max_out: i64,
    max_surv: i64,
    max_killed: i64,
    kill_n: i64,
    max_kill: i64,
    sec_n: i64,
    max_sec: i64,
    xp_n: i64,
    max_xp: i64,
}
fn rollups(db: &Connection, first: i64, last: i64, level: i64) -> R<Vec<Rollup>> {
    let group = match level {
        3 => "mode AS m,map AS mp,role AS r,cycle AS c",
        2 => "mode AS m,0 AS mp,0 AS r,cycle AS c",
        1 => "0 AS m,0 AS mp,0 AS r,'' AS c",
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let sql = format!(
        "SELECT {group},sum(raids),sum(known_outcome),sum(survived),sum(killed),sum(kills),sum(known_kills),sum(seconds),sum(known_seconds),sum(xp),sum(known_xp) FROM daily_totals WHERE day BETWEEN ?1 AND ?2 GROUP BY m,mp,r,c"
    );
    let mut st = db.prepare(&sql).map_err(unavailable)?;
    let rows = st
        .query_map(params![first, last], |r| {
            Ok(Rollup {
                scope: (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?),
                sums: [
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                ],
            })
        })
        .map_err(unavailable)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(unavailable)
}
fn privacy_for(
    db: &Connection,
    kind: &str,
    first: i64,
    last: i64,
    scope: &Scope,
) -> R<Option<Privacy>> {
    db.query_row("SELECT n,largest_raids,total_raids,out_n,max_out,max_surv,max_killed,kills_n,max_kills,sec_n,max_sec,xp_n,max_xp FROM privacy_counts WHERE kind=?1 AND first_day=?2 AND last_day=?3 AND mode=?4 AND map=?5 AND role=?6 AND cycle=?7",params![kind,first,last,scope.0,scope.1,scope.2,scope.3],|r|Ok(Privacy{n:r.get(0)?,largest:r.get(1)?,total:r.get(2)?,out_n:r.get(3)?,max_out:r.get(4)?,max_surv:r.get(5)?,max_killed:r.get(6)?,kill_n:r.get(7)?,max_kill:r.get(8)?,sec_n:r.get(9)?,max_sec:r.get(10)?,xp_n:r.get(11)?,max_xp:r.get(12)?})).optional().map_err(unavailable)
}
fn nondominant(largest: i64, total: i64) -> bool {
    largest >= 0 && largest.saturating_mul(2) <= total
}
#[derive(Clone)]
struct SafeRollup {
    kind: String,
    first: i64,
    last: i64,
    level: i64,
    row: Rollup,
    privacy: Privacy,
}
fn safe_partition(
    db: &Connection,
    kind: &str,
    first: i64,
    last: i64,
    level: i64,
    k: i64,
) -> R<Option<Vec<SafeRollup>>> {
    let mut result = Vec::new();
    for row in rollups(db, first, last, level)? {
        let p = privacy_for(db, kind, first, last, &row.scope)?
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if p.total != row.sums[0]
            || p.n <= 0
            || p.n > p.total
            || p.largest <= 0
            || p.largest > p.total
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if p.n < k || !nondominant(p.largest, p.total) {
            return Ok(None);
        }

        result.push(SafeRollup {
            kind: kind.into(),
            first,
            last,
            level,
            row,
            privacy: p,
        });
    }
    Ok(Some(result))
}
fn write_safe_extra(db: &Connection, s: &SafeRollup, k: i64) -> R<bool> {
    let (mode, map, role, cycle) = &s.row.scope;
    let mut st=db.prepare("SELECT metric,bucket,sum(observations),sum(value) FROM daily_extra WHERE day BETWEEN ?1 AND ?2 AND (?3=0 OR mode=?3) AND (?4=0 OR map=?4) AND (?5=0 OR role=?5) AND (?3=0 OR cycle=?6) GROUP BY metric,bucket").map_err(unavailable)?;
    let rows = st
        .query_map(params![s.first, s.last, mode, map, role, cycle], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .map_err(unavailable)?;
    // Atomic distribution by metric. Never retain one common category and a
    // total from which a single suppressed category is trivially recovered.
    type Bucket = (String, i64, i64, i64, bool);
    let mut groups = std::collections::BTreeMap::<String, Vec<Bucket>>::new();
    for row in rows {
        let (metric, bucket, obs, val) = row.map_err(unavailable)?;
        let p:Option<(i64,i64,i64,i64,i64)>=db.query_row("SELECT n,max_observations,total_observations,max_value,total_value FROM extra_privacy WHERE kind=?1 AND first_day=?2 AND last_day=?3 AND mode=?4 AND map=?5 AND role=?6 AND cycle=?7 AND metric=?8 AND bucket=?9",params![s.kind,s.first,s.last,mode,map,role,cycle,metric,bucket],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(unavailable)?;
        let (n, maxobs, totalobs, maxval, totalval) = p.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if n <= 0
            || n > obs
            || obs != totalobs
            || val != totalval
            || maxobs <= 0
            || maxobs > obs
            || maxval < 0
            || maxval > val
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let safe = n >= k && nondominant(maxobs, obs) && nondominant(maxval, val);
        groups
            .entry(metric)
            .or_default()
            .push((bucket, obs, val, n, safe));
    }
    let mut expected=db.prepare("SELECT metric,bucket,total_observations,total_value FROM extra_privacy WHERE kind=?1 AND first_day=?2 AND last_day=?3 AND mode=?4 AND map=?5 AND role=?6 AND cycle=?7").map_err(unavailable)?;
    let checked = expected
        .query_map(
            params![s.kind, s.first, s.last, mode, map, role, cycle],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .map_err(unavailable)?;
    for item in checked {
        let (metric, bucket, obs, val) = item.map_err(unavailable)?;
        if !groups.get(&metric).is_some_and(|rows| {
            rows.iter()
                .any(|r| r.0 == bucket && r.1 == obs && r.2 == val)
        }) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    let mut blocked = std::collections::BTreeSet::<String>::new();
    for (metric, rows) in &groups {
        let obs = rows.iter().map(|r| r.1).sum::<i64>();
        // Do not separately expose a tiny residual missing denominator
        // against the same cohort's total raid count.
        let missing = s.row.sums[0].saturating_sub(obs);
        if rows.iter().any(|r| !r.4) || (missing > 0 && missing < k) {
            blocked.insert(metric.clone());
        }
    }
    // Related metric and denominator are one publication family.
    for family in [
        &["kill_weapon", "kill_weapon_known"][..],
        &["kill_hit_zone", "kill_hit_zone_known"][..],
        &["raid_outcome", "death_hit_zone", "death_hit_zone_known"][..],
        &["pmc_level", "pmc_level_band"][..],
        &[
            "shots",
            "hits",
            "accuracy_bp",
            "accuracy_observed_shots",
            "accuracy_observed_hits",
        ][..],
    ] {
        if family.iter().any(|m| blocked.contains(*m)) {
            blocked.extend(family.iter().map(|m| (*m).to_owned()));
        }
    }
    for (metric, rows) in groups {
        if blocked.contains(&metric) {
            continue;
        }
        for (bucket, obs, val, n, _) in rows {
            db.execute(
                "INSERT INTO archive.extra_totals VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    s.kind, s.first, s.last, mode, map, role, cycle, metric, bucket, n, obs, val
                ],
            )
            .map_err(unavailable)?;
        }
    }
    Ok(!blocked.contains("raid_outcome"))
}
fn write_safe(db: &Connection, s: SafeRollup, k: i64) -> R<()> {
    let complete_outcome = write_safe_extra(db, &s, k)?;
    let d = s.row.sums;
    let p = &s.privacy;
    // Core summaries only with complete observed denominators in this
    // conservative proof. Missing values are never silently zero-filled.
    // Requires a reviewed broader-period alternative for useful partial data.
    let outcome = complete_outcome
        && p.out_n >= k
        && d[1] == d[0]
        && nondominant(p.max_out, d[1])
        && nondominant(p.max_surv, d[2])
        && nondominant(p.max_killed, d[3]);
    let kills = p.kill_n >= k && d[5] == d[0] && nondominant(p.max_kill, d[4]);
    let seconds = p.sec_n >= k && d[7] == d[0] && nondominant(p.max_sec, d[6]);
    let xp = p.xp_n >= k && d[9] == d[0] && nondominant(p.max_xp, d[8]);
    db.execute("INSERT INTO archive.daily_totals VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)",params![s.kind,s.first,s.last,s.level,s.row.scope.0,s.row.scope.1,s.row.scope.2,s.row.scope.3,p.n,d[0],outcome.then_some(d[1]),outcome.then_some(d[2]),outcome.then_some(d[3]),kills.then_some(d[4]),kills.then_some(d[5]),seconds.then_some(d[6]),seconds.then_some(d[7]),xp.then_some(d[8]),xp.then_some(d[9])]).map_err(unavailable)?;
    // Totals, extra distributions and rankings share exactly the selected
    // disjoint time/scope partition. Never export finer/overlapping rank
    // groups (day vs pooled week, map vs pooled mode, month/season vs days).
    for (metric, allowed) in [
        ("raids", true),
        ("kills", kills),
        ("seconds", seconds),
        ("xp", xp),
    ] {
        if !allowed {
            continue;
        }
        let (mode, map, role, cycle) = &s.row.scope;
        let mut st=db.prepare("SELECT value,installations FROM rank_hist WHERE kind=?1 AND first_day=?2 AND last_day=?3 AND mode=?4 AND map=?5 AND role=?6 AND cycle=?7 AND metric=?8 ORDER BY value").map_err(unavailable)?;
        let values = st
            .query_map(
                params![s.kind, s.first, s.last, mode, map, role, cycle, metric],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .map_err(unavailable)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(unavailable)?;
        if values.iter().map(|(_, n)| *n).sum::<i64>() != p.n {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        for (lo, hi, n) in rank_bins(metric, &values, k) {
            db.execute(
                "INSERT INTO archive.rank_hist VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                params![
                    s.kind, s.first, s.last, mode, map, role, cycle, metric, lo, hi, n
                ],
            )
            .map_err(unavailable)?;
        }
    }
    Ok(())
}
fn rank_bins(metric: &str, values: &[(i64, i64)], k: i64) -> Vec<(i64, i64, i64)> {
    let edges: &[i64] = match metric {
        "raids" => &[4, 9, 19, 49, 99, 249, 499, 999, 2499, i64::MAX],
        "kills" => &[4, 9, 19, 49, 99, 249, 499, 999, 2499, i64::MAX],
        "seconds" => &[
            3599,
            10799,
            21599,
            43199,
            86399,
            259199,
            604799,
            2591999,
            i64::MAX,
        ],
        "xp" => &[
            999,
            4999,
            9999,
            24999,
            49999,
            99999,
            249999,
            499999,
            999999,
            i64::MAX,
        ],
        _ => return Vec::new(),
    };
    if values.iter().any(|(v, n)| *v < 0 || *n <= 0) {
        return Vec::new();
    }
    let mut remaining = values.iter().map(|(_, n)| *n).sum::<i64>();
    if remaining < k {
        return Vec::new();
    }
    let mut counts = vec![0i64; edges.len()];
    for (value, n) in values {
        let idx = edges.iter().position(|edge| value <= edge).unwrap();
        counts[idx] += n;
    }
    // Fixed predeclared edges; include empty leading/trailing ranges. A
    // small tail joins the preceding range, never disclosing observed min/max.
    let mut result = Vec::new();
    let mut lo = 0;
    let mut count = 0;
    for (&hi, n) in edges.iter().zip(counts) {
        count += n;
        if count >= k && remaining - count >= k && hi != i64::MAX {
            result.push((lo, hi, count));
            remaining -= count;
            lo = hi + 1;
            count = 0;
        }
    }
    if count >= k {
        result.push((lo, i64::MAX, count));
    }
    result
}
fn archive_projection(db: &Connection, today: i64, k: i64) -> R<()> {
    if k < 5 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let watermark: i64 = db
        .query_row("SELECT day FROM sealed_watermark WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(unavailable)?;
    let (store, cursor): ([u8; 16], i64) = db
        .query_row(
            "SELECT store_id,closed_through FROM archive_control WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(unavailable)?;
    let sealed = watermark.min(today - GRACE - 1);
    let through = sealed - (sealed + 4).rem_euclid(7); // last complete sealed ISO week, Sunday
    if through <= cursor {
        return Err(StatusCode::CONFLICT);
    }
    // Immutable chunk keys, one disjoint range, and explicit policy version.
    db.execute_batch("ATTACH ':memory:' AS archive; CREATE TABLE archive.daily_totals(kind TEXT,first_day INTEGER,last_day INTEGER,level INTEGER,mode INTEGER,map INTEGER,role INTEGER,cycle TEXT,contributors INTEGER,raids INTEGER,known_outcome INTEGER,survived INTEGER,killed INTEGER,kills INTEGER,known_kills INTEGER,seconds INTEGER,known_seconds INTEGER,xp INTEGER,known_xp INTEGER,PRIMARY KEY(kind,first_day,last_day,mode,map,role,cycle)) WITHOUT ROWID; CREATE TABLE archive.extra_totals(kind TEXT,first_day INTEGER,last_day INTEGER,mode INTEGER,map INTEGER,role INTEGER,cycle TEXT,metric TEXT,bucket TEXT,contributors INTEGER,observations INTEGER,value INTEGER,PRIMARY KEY(kind,first_day,last_day,mode,map,role,cycle,metric,bucket)) WITHOUT ROWID; CREATE TABLE archive.rank_hist(kind TEXT,first_day INTEGER,last_day INTEGER,mode INTEGER,map INTEGER,role INTEGER,cycle TEXT,metric TEXT,low INTEGER,high INTEGER,installations INTEGER,PRIMARY KEY(kind,first_day,last_day,mode,map,role,cycle,metric,low,high)) WITHOUT ROWID; CREATE TABLE archive.metadata(store_id BLOB PRIMARY KEY CHECK(length(store_id)=16),first_day INTEGER,closed_through_day INTEGER,minimum_cohort INTEGER,policy INTEGER) WITHOUT ROWID;").map_err(unavailable)?;
    db.execute(
        "INSERT INTO archive.metadata VALUES(?1,?2,?3,?4,1)",
        params![store.as_slice(), cursor + 1, through, k],
    )
    .map_err(unavailable)?;
    // Every nonempty candidate day in this range must have both its day
    // and complete weekly closure markers. Missing marker is corruption,
    // never an intentional suppression decision.
    let unclosed:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM (SELECT DISTINCT day FROM daily_totals WHERE day BETWEEN ?1 AND ?2) d WHERE NOT EXISTS(SELECT 1 FROM closed_periods c WHERE c.kind='day' AND c.first_day=d.day AND c.last_day=d.day) OR NOT EXISTS(SELECT 1 FROM closed_periods c WHERE c.kind='week' AND c.first_day=d.day-((d.day+3)%7) AND c.last_day=d.day-((d.day+3)%7)+6))",params![cursor+1,through],|r|r.get(0)).map_err(unavailable)?;
    if unclosed {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    {
        let mut st=db.prepare("SELECT kind,first_day,last_day,facts,evidence FROM closed_periods WHERE first_day>=?1 AND last_day<=?2").map_err(unavailable)?;
        let rows = st
            .query_map(params![cursor + 1, through], |r| {
                Ok((
                    Period {
                        kind: r.get(0)?,
                        first: r.get(1)?,
                        last: r.get(2)?,
                    },
                    r.get::<_, i64>(3)?,
                    r.get::<_, [u8; 32]>(4)?,
                ))
            })
            .map_err(unavailable)?;
        for row in rows {
            let (period, facts, evidence) = row.map_err(unavailable)?;
            let sum: i64 = db
                .query_row(
                    "SELECT coalesce(sum(raids),0) FROM daily_totals WHERE day BETWEEN ?1 AND ?2",
                    params![period.first, period.last],
                    |r| r.get(0),
                )
                .map_err(unavailable)?;
            if sum != facts || period_evidence_digest(db, &period)? != evidence {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        let orphan:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM privacy_counts p WHERE p.kind='day' AND p.first_day BETWEEN ?1 AND ?2 AND p.mode<>0 AND p.map<>0 AND p.role<>0 AND NOT EXISTS(SELECT 1 FROM daily_totals d WHERE d.day=p.first_day AND d.mode=p.mode AND d.map=p.map AND d.role=p.role AND d.cycle=p.cycle AND d.raids=p.total_raids))",params![cursor+1,through],|r|r.get(0)).map_err(unavailable)?;
        if orphan {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    let weeks = {
        let mut st = db
            .prepare(
                "SELECT first_day,last_day FROM closed_periods WHERE kind='week' AND first_day>=?1 AND last_day<=?2",
            )
            .map_err(unavailable)?;
        let rows = st
            .query_map(params![cursor + 1, through], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(unavailable)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(unavailable)?
    };
    for (first, last) in weeks {
        let days = {
            let mut st=db.prepare("SELECT DISTINCT day FROM daily_totals WHERE day BETWEEN ?1 AND ?2 ORDER BY day").map_err(unavailable)?;
            let rows = st
                .query_map(params![first, last], |r| r.get::<_, i64>(0))
                .map_err(unavailable)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(unavailable)?
        };
        let mut day_rows = Vec::new();
        let mut use_week = false;
        for d in days {
            let mut found = false;
            for level in [3, 2, 1] {
                if let Some(rows) = safe_partition(db, "day", d, d, level, k)? {
                    day_rows.extend(rows);
                    found = true;
                    break;
                }
            }
            if !found {
                use_week = true;
                break;
            }
        }
        if use_week {
            if let Some(rows) = safe_partition(db, "week", first, last, 1, k)? {
                for row in rows {
                    write_safe(db, row, k)?;
                }
            }
        } else {
            for row in day_rows {
                write_safe(db, row, k)?;
            }
        }
    }
    // No additional histogram pass: write_safe emitted only matching
    // disjoint scopes. Month/season and finer map candidates stay temporary
    // and must be purged after verified archive publication.
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct ArchiveProof {
    store: [u8; 16],
    first: i64,
    through: i64,
    k: i64,
    digest: [u8; 32],
    logical: [u8; 32],
}
fn digest_file(p: &Path) -> R<[u8; 32]> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(p).map_err(unavailable)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut f = std::fs::File::open(p).map_err(unavailable)?;
    let mut h = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(unavailable)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    h.finish().as_ref().try_into().map_err(unavailable)
}
const ARCHIVE_COLUMNS: &[(&str, &str, &str)] = &[
    (
        "daily_totals",
        "kind,first_day,last_day,level,mode,map,role,cycle,contributors,raids,known_outcome,survived,killed,kills,known_kills,seconds,known_seconds,xp,known_xp",
        "kind,first_day,last_day,mode,map,role,cycle",
    ),
    (
        "extra_totals",
        "kind,first_day,last_day,mode,map,role,cycle,metric,bucket,contributors,observations,value",
        "kind,first_day,last_day,mode,map,role,cycle,metric,bucket",
    ),
    (
        "metadata",
        "store_id,first_day,closed_through_day,minimum_cohort,policy",
        "store_id",
    ),
    (
        "rank_hist",
        "kind,first_day,last_day,mode,map,role,cycle,metric,low,high,installations",
        "kind,first_day,last_day,mode,map,role,cycle,metric,low,high",
    ),
];
fn logical_archive_digest(db: &Connection, schema: &str) -> R<[u8; 32]> {
    if !matches!(schema, "main" | "archive") {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut h = ring::digest::Context::new(&ring::digest::SHA256);
    for &(table, columns, keys) in ARCHIVE_COLUMNS {
        let expected = columns.split(',').collect::<Vec<_>>();
        let key_order = keys.split(',').collect::<Vec<_>>();
        let mut info = db
            .prepare(&format!("PRAGMA {schema}.table_xinfo({table})"))
            .map_err(unavailable)?;
        let rows = info
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })
            .map_err(unavailable)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(unavailable)?;
        if rows.len() != expected.len() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        for ((name, ty, pk, hidden), want) in rows.iter().zip(&expected) {
            let want_type = if *want == "store_id" {
                "BLOB"
            } else if matches!(*want, "kind" | "cycle" | "metric" | "bucket") {
                "TEXT"
            } else {
                "INTEGER"
            };
            let want_pk = key_order
                .iter()
                .position(|v| v == want)
                .map_or(0, |i| i as i64 + 1);
            if name != want || ty != want_type || *pk != want_pk || *hidden != 0 {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        h.update(table.as_bytes());
        h.update(&[0]);
        let mut st = db
            .prepare(&format!(
                "SELECT {columns} FROM {schema}.{table} ORDER BY {keys}"
            ))
            .map_err(unavailable)?;
        let mut rows = st.query([]).map_err(unavailable)?;
        let mut count = 0u64;
        while let Some(row) = rows.next().map_err(unavailable)? {
            count += 1;
            h.update(&[0xfe]);
            for i in 0..expected.len() {
                use rusqlite::types::ValueRef;
                match row.get_ref(i).map_err(unavailable)? {
                    ValueRef::Null => h.update(&[0]),
                    ValueRef::Integer(v) => {
                        h.update(&[1]);
                        h.update(&v.to_le_bytes());
                    }
                    ValueRef::Text(v) => {
                        h.update(&[2]);
                        h.update(&(v.len() as u64).to_le_bytes());
                        h.update(v);
                    }
                    ValueRef::Blob(v) => {
                        h.update(&[3]);
                        h.update(&(v.len() as u64).to_le_bytes());
                        h.update(v);
                    }
                    _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
                }
            }
        }
        h.update(&[0xff]);
        h.update(&count.to_le_bytes());
    }
    h.finish().as_ref().try_into().map_err(unavailable)
}
#[cfg(all(test, unix))]
fn file_identity(path: &Path) -> R<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).map_err(unavailable)?;
    Ok((m.dev(), m.ino()))
}
#[cfg(all(test, windows))]
fn file_identity(path: &Path) -> R<(u64, u64)> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct FileInfo {
        attributes: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        written: [u32; 2],
        volume: u32,
        size_hi: u32,
        size_lo: u32,
        links: u32,
        index_hi: u32,
        index_lo: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(h: *mut c_void, info: *mut FileInfo) -> i32;
    }
    let f = std::fs::File::open(path).map_err(unavailable)?;
    let mut info = std::mem::MaybeUninit::uninit();
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle(), info.as_mut_ptr()) };
    if ok == 0 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let i = unsafe { info.assume_init() };
    Ok((
        u64::from(i.volume),
        (u64::from(i.index_hi) << 32) | u64::from(i.index_lo),
    ))
}
fn require_no_compact_sidecars(p: &Path) -> R<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut path = p.as_os_str().to_os_string();
        path.push(suffix);
        match std::fs::symlink_metadata(PathBuf::from(path)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
        }
    }
    Ok(())
}
fn require_compact_header(p: &Path) -> R<()> {
    super::gate::regular(p)?;
    let len = std::fs::metadata(p).map_err(unavailable)?.len();
    if !(100..=super::gate::CAP).contains(&len) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    require_no_compact_sidecars(p)?;
    let mut header = [0u8; 100];
    std::io::Read::read_exact(
        &mut std::fs::File::open(p).map_err(unavailable)?,
        &mut header,
    )
    .map_err(unavailable)?;
    if &header[..16] != b"SQLite format 3\0" || header[18] != 1 || header[19] != 1 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn memory_temp_store(db: &Connection) -> R<()> {
    db.pragma_update(None, "temp_store", "MEMORY")
        .map_err(unavailable)?;
    if db
        .pragma_query_value(None, "temp_store", |r| r.get::<_, i64>(0))
        .map_err(unavailable)?
        != 2
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn inspect_archive(p: &Path) -> R<ArchiveProof> {
    // Even an aggregate candidate is untrusted until physical/semantic
    // validation, so it may not force plaintext SQLite auxiliary files.
    require_compact_header(p)?;
    let digest = digest_file(p)?;
    let a = Connection::open_with_flags(
        p,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(unavailable)?;
    memory_temp_store(&a)?;
    let actual = std::fs::metadata(p).map_err(unavailable)?.len();
    let pages: i64 = a
        .pragma_query_value(None, "page_count", |r| r.get(0))
        .map_err(unavailable)?;
    let page_size: i64 = a
        .pragma_query_value(None, "page_size", |r| r.get(0))
        .map_err(unavailable)?;
    let free: i64 = a
        .pragma_query_value(None, "freelist_count", |r| r.get(0))
        .map_err(unavailable)?;
    if pages <= 0
        || page_size <= 0
        || (pages as u64).checked_mul(page_size as u64) != Some(actual)
        || free != 0
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    require_no_compact_sidecars(p)?;
    let schema_objects: i64 = a
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type<>'table'",
            [],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    if schema_objects != 0 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if a.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
        .map_err(unavailable)?
        != "ok"
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut st = a
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")
        .map_err(unavailable)?;
    let names = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(unavailable)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(unavailable)?;
    if names != ["daily_totals", "extra_totals", "metadata", "rank_hist"] {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let (store, first, through, k, policy): ([u8; 16], i64, i64, i64, i64) = a
        .query_row(
            "SELECT store_id,first_day,closed_through_day,minimum_cohort,policy FROM metadata",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map_err(unavailable)?;
    if first < 0
        || through < first
        || through.checked_add(4).is_none_or(|x| x.rem_euclid(7) != 0)
        || k < 5
        || policy != 1
        || a.query_row("SELECT count(*) FROM metadata", [], |r| r.get::<_, i64>(0))
            .map_err(unavailable)?
            != 1
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let invalid:i64=a.query_row("SELECT count(*) FROM daily_totals WHERE first_day<?1 OR last_day>?2 OR contributors<?3 OR first_day>last_day OR kind NOT IN ('day','week')",params![first,through,k],|r|r.get(0)).map_err(unavailable)?;
    let linked_extra:i64=a.query_row("SELECT count(*) FROM extra_totals e LEFT JOIN daily_totals d USING(kind,first_day,last_day,mode,map,role,cycle) WHERE d.kind IS NULL OR e.contributors<?1",[k],|r|r.get(0)).map_err(unavailable)?;
    let linked_rank:i64=a.query_row("SELECT count(*) FROM rank_hist h LEFT JOIN daily_totals d USING(kind,first_day,last_day,mode,map,role,cycle) WHERE d.kind IS NULL OR h.installations<?1 OR h.low>h.high",[k],|r|r.get(0)).map_err(unavailable)?;
    if invalid + linked_extra + linked_rank != 0 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Re-read digest after read-only verification; production needs a private
    // immutable path and authenticated off-host receipt, not just this proof.
    if digest_file(p)? != digest {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let logical = logical_archive_digest(&a, "main")?;
    Ok(ArchiveProof {
        store,
        first,
        through,
        k,
        digest,
        logical,
    })
}
type Prepared = ([u8; 16], i64, i64, i64, [u8; 32], Option<Vec<u8>>);
fn pending_archive(db: &Connection) -> R<Option<Prepared>> {
    db.query_row("SELECT store_id,first_day,through_day,k,logical_digest,file_digest FROM archive_prepared WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional().map_err(unavailable)
}
fn prepare_archive_file(
    db: &mut Connection,
    today: i64,
    k: i64,
    root: &Path,
) -> R<(PathBuf, ArchiveProof)> {
    let result = prepare_archive_inner(db, today, k, root);
    if result.is_err() {
        let _ = db.execute_batch("DETACH archive");
    }
    result
}
fn require_retention_safe(db: &Connection) -> R<()> {
    let fault: i64 = db
        .query_row("SELECT fault FROM retention_fault WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(unavailable)?;
    if fault != 0 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn prepare_archive_inner(
    db: &mut Connection,
    today: i64,
    k: i64,
    root: &Path,
) -> R<(PathBuf, ArchiveProof)> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    require_retention_safe(&tx)?;
    let pending = pending_archive(&tx)?;
    let (projection_today, projection_k) = pending
        .as_ref()
        .map_or((today, k), |x| (x.2 + GRACE + 1, x.3));
    archive_projection(&tx, projection_today, projection_k)?;
    let (store, first, through, k): ([u8; 16], i64, i64, i64) = tx
        .query_row(
            "SELECT store_id,first_day,closed_through_day,minimum_cohort FROM archive.metadata",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(unavailable)?;
    let logical = logical_archive_digest(&tx, "archive")?;
    if let Some((old_store, old_first, old_through, old_k, old_logical, _)) = &pending {
        if (*old_store, *old_first, *old_through, *old_k, *old_logical)
            != (store, first, through, k, logical)
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else {
        tx.execute(
            "INSERT INTO archive_prepared VALUES(1,?1,?2,?3,?4,?5,NULL)",
            params![store.as_slice(), first, through, k, logical.as_slice()],
        )
        .map_err(unavailable)?;
    }
    tx.commit().map_err(unavailable)?;
    let temporary = root.join(format!("pending-{first}-{through}.db"));
    let destination = root.join(format!("sealed-{first}-{through}.db"));
    let bound = pending.as_ref().is_some_and(|x| x.5.is_some());
    if !bound {
        for prior in [&temporary, &destination] {
            if prior.exists() {
                let meta = std::fs::symlink_metadata(prior).map_err(unavailable)?;
                if !meta.is_file() || meta.file_type().is_symlink() {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
                let mut nonce = [0u8; 16];
                SystemRandom::new().fill(&mut nonce).map_err(unavailable)?;
                let quarantine = root.join(format!(
                    "unbound-{}-{}-{}.db",
                    through,
                    crate::now_ms(),
                    nonce.iter().map(|b| format!("{b:02x}")).collect::<String>()
                ));
                if quarantine.exists() {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
                std::fs::rename(prior, quarantine).map_err(unavailable)?;
            }
        }
        db.execute(
            "VACUUM archive INTO ?1",
            [temporary.to_str().ok_or(StatusCode::SERVICE_UNAVAILABLE)?],
        )
        .map_err(unavailable)?;
    }
    let existing = if destination.exists() {
        Some(&destination)
    } else if temporary.exists() {
        Some(&temporary)
    } else {
        None
    };
    if existing.is_none() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    db.execute_batch("DETACH archive").map_err(unavailable)?;
    let candidate = existing.unwrap_or(&temporary);
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(candidate)
        .and_then(|f| f.sync_all())
        .map_err(unavailable)?;
    let proof = inspect_archive(candidate)?;
    if (
        proof.store,
        proof.first,
        proof.through,
        proof.k,
        proof.logical,
    ) != (store, first, through, k, logical)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let Some((ps, pf, pt, pk, pl, pd)) = pending_archive(&tx)? else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    if (ps, pf, pt, pk, pl) != (store, first, through, k, logical)
        || pd.as_deref().is_some_and(|d| d != proof.digest.as_slice())
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if tx.execute("UPDATE archive_prepared SET file_digest=?1 WHERE id=1 AND logical_digest=?2 AND through_day=?3",params![proof.digest.as_slice(),logical.as_slice(),through]).map_err(unavailable)?!=1{return Err(StatusCode::SERVICE_UNAVAILABLE)}
    tx.commit().map_err(unavailable)?;
    if !destination.exists() {
        std::fs::hard_link(&temporary, &destination).map_err(unavailable)?;
    }
    if inspect_archive(&destination)? != proof {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if temporary.exists() {
        if inspect_archive(&temporary)? != proof {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        std::fs::remove_file(&temporary).map_err(unavailable)?;
    }
    #[cfg(unix)]
    std::fs::File::open(root)
        .and_then(|f| f.sync_all())
        .map_err(unavailable)?;
    Ok((destination, proof))
}
fn require_authoritative_archive(db: &Connection, proof: &ArchiveProof) -> R<()> {
    let (store, through, last, first): ([u8; 16], i64, Option<Vec<u8>>, Option<i64>) = db
        .query_row(
            "SELECT store_id,closed_through,last_digest,last_first FROM archive_control WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(unavailable)?;
    let sealed: i64 = db
        .query_row("SELECT day FROM sealed_watermark WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(unavailable)?;
    let residue:i64=db.query_row("SELECT (SELECT count(*) FROM staged_events WHERE day<=?1)+(SELECT count(*) FROM week_pending WHERE day<=?1)+(SELECT count(*) FROM daily_totals WHERE day<=?1)+(SELECT count(*) FROM daily_extra WHERE day<=?1)+(SELECT count(*) FROM privacy_counts WHERE last_day<=?1)+(SELECT count(*) FROM extra_privacy WHERE last_day<=?1)+(SELECT count(*) FROM rank_hist WHERE last_day<=?1)+(SELECT count(*) FROM closed_periods WHERE last_day<=?1)",[proof.through],|r|r.get(0)).map_err(unavailable)?;
    if store != proof.store
        || through != proof.through
        || last.as_deref() != Some(proof.digest.as_slice())
        || first != Some(proof.first)
        || sealed < through
        || residue != 0
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
#[cfg(test)]
fn require_complete_archive_chain(
    db: &Connection,
    authoritative: &[(PathBuf, ArchiveProof)],
) -> R<()> {
    // The supplied chain must come from an external authenticated monotonic
    // ledger in production; this local proof verifies all listed artifacts,
    // contiguous ranges from genesis, and exact final cursor/digest.
    let mut next = 0;
    let mut lineage = None;
    for (path, proof) in authoritative {
        if proof.first != next
            || lineage.is_some_and(|s| s != proof.store)
            || inspect_archive(path)? != *proof
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        lineage = Some(proof.store);
        next = proof
            .through
            .checked_add(1)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    }
    let (_, last) = authoritative
        .last()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    require_authoritative_archive(db, last)
}
#[cfg(test)]
fn commit_verified_archive(
    db: &mut Connection,
    source: &Path,
    verified_copy: &Path,
    proof: &ArchiveProof,
) -> R<()> {
    // Independent local file identities, not merely two path aliases.
    // Real off-host authenticated receipt and complete monotonic external
    // ledger remain mandatory before production.
    if file_identity(source)? == file_identity(verified_copy)?
        || inspect_archive(source)? != *proof
        || inspect_archive(verified_copy)? != *proof
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(verified_copy)
        .and_then(|f| f.sync_all())
        .map_err(unavailable)?;
    commit_prepared(db, proof, None)
}
fn commit_prepared(
    db: &mut Connection,
    proof: &ArchiveProof,
    receipt: Option<&super::gate::Verified>,
) -> R<()> {
    db.pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    // Only an independently authenticated exact receipt can finish an already
    // bound projection after expiry. This does not clear retention_fault, revive
    // a fact or authorize any later candidate. Unsigned/local projection
    // commits must still have clean retention.
    if receipt.is_none() {
        require_retention_safe(&tx)?;
    }
    let (store, cursor): ([u8; 16], i64) = tx
        .query_row(
            "SELECT store_id,closed_through FROM archive_control WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(unavailable)?;
    if store != proof.store {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if let Some(receipt) = receipt {
        if receipt.store != proof.store
            || receipt.receipt.archive_cursor != proof.through
            || receipt.last_archive_digest != Some(proof.digest)
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let chunk = receipt
            .receipt
            .archive_chain
            .last()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if chunk.first != proof.first || hex::<32>(&chunk.logical_sha256) != Some(proof.logical) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        super::gate::check_and_record_receipt(&tx, receipt)?;
    }
    if cursor == proof.through {
        require_authoritative_archive(&tx, proof)?;
        tx.commit().map_err(unavailable)?;
        checkpoint_secure(db)?;
        return Ok(());
    }
    let sealed: i64 = tx
        .query_row("SELECT day FROM sealed_watermark WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(unavailable)?;
    let Some((ps, pf, pt, pk, pl, pd)) = pending_archive(&tx)? else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    if (ps, pf, pt, pk, pl)
        != (
            proof.store,
            proof.first,
            proof.through,
            proof.k,
            proof.logical,
        )
        || pd.as_deref() != Some(proof.digest.as_slice())
        || proof.first != cursor + 1
        || proof.through <= cursor
        || proof.through > sealed
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let unsealed:i64=tx.query_row("SELECT (SELECT count(*) FROM staged_events WHERE day<=?1)+(SELECT count(*) FROM week_pending WHERE day<=?1)+(SELECT count(*) FROM period_keys WHERE kind<>'quota' AND last_day<=?1)",[proof.through],|r|r.get(0)).map_err(unavailable)?;
    if unsealed != 0 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    for table in ["daily_totals", "daily_extra"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE day<=?1"),
            [proof.through],
        )
        .map_err(unavailable)?;
    }
    for table in [
        "privacy_counts",
        "extra_privacy",
        "rank_hist",
        "closed_periods",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE last_day<=?1"),
            [proof.through],
        )
        .map_err(unavailable)?;
    }
    if tx.execute("UPDATE archive_control SET closed_through=?1,last_digest=?2,last_first=?3 WHERE id=1 AND closed_through=?4 AND store_id=?5",params![proof.through,proof.digest.as_slice(),proof.first,cursor,proof.store.as_slice()]).map_err(unavailable)?!=1{return Err(StatusCode::SERVICE_UNAVAILABLE)}
    if tx
        .execute(
            "DELETE FROM archive_prepared WHERE id=1 AND logical_digest=?1 AND file_digest=?2",
            params![proof.logical.as_slice(), proof.digest.as_slice()],
        )
        .map_err(unavailable)?
        != 1
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    tx.execute("UPDATE continuity SET seq=seq+1 WHERE id=1", [])
        .map_err(unavailable)?;
    tx.commit().map_err(unavailable)?;
    checkpoint_secure(db)?;
    require_authoritative_archive(db, proof)
}
fn checkpoint_secure(db: &Connection) -> R<()> {
    let mode: String = db
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .map_err(unavailable)?;
    if mode.eq_ignore_ascii_case("wal") {
        let busy: i64 = db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .map_err(unavailable)?;
        if busy != 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ok(())
}
#[cfg(test)]
fn packet(id: u8, rev: u64, day: i64, map: &str, kills: Option<u32>) -> Packet {
    serde_json::from_value(json!({"version":3,"raids":[{"id":format!("{id:02x}").repeat(32),"revision":rev,"day":day,"map":map,"mode":"regular","role":"pmc","outcome":"survived","duration_seconds":120,"stats":{"kills":kills,"victims":[],"details":[]}}]})).unwrap()
}
#[cfg(test)]
fn totals(db: &Connection) -> (i64, i64, i64, i64) {
    db.query_row("SELECT coalesce(sum(raids),0),coalesce(sum(kills),0),coalesce(sum(known_kills),0),coalesce(sum(seconds),0) FROM daily_totals",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap()
}
#[cfg(test)]
fn cred(i: u8) -> Credential {
    Credential {
        id: [i; 16],
        hash: [i + 1; 32],
    }
}
#[test]
fn exact_revisions_unknowns_and_atomic_expiry() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let now = 20818;
    let c = cred(1);
    submit(&mut db, c, packet(1, 1, now, "unknown", Some(0)), now, &[]).unwrap();
    submit(&mut db, c, packet(1, 1, now, "unknown", Some(0)), now, &[]).unwrap();
    assert_eq!(totals(&db), (1, 0, 1, 120));
    assert_eq!(
        submit(&mut db, c, packet(1, 1, now, "customs", Some(1)), now, &[]),
        Err(StatusCode::CONFLICT)
    );
    assert_eq!(
        submit(
            &mut db,
            cred(2),
            packet(1, 2, now, "customs", Some(1)),
            now,
            &[]
        ),
        Err(StatusCode::UNAUTHORIZED)
    );
    submit(&mut db, c, packet(1, 2, now, "customs", Some(1)), now, &[]).unwrap();
    assert_eq!(totals(&db), (1, 1, 1, 120));
    submit(&mut db, c, packet(1, 1, now, "unknown", Some(0)), now, &[]).unwrap();
    assert_eq!(totals(&db), (1, 1, 1, 120));
    assert_eq!(
        submit(
            &mut db,
            c,
            packet(1, 3, now - 1, "customs", Some(1)),
            now,
            &[]
        ),
        Err(StatusCode::CONFLICT)
    );
    let mut p = packet(2, 1, now, "customs", None);
    p.raids
        .extend(packet(3, 1, now - GRACE - 1, "woods", Some(2)).raids);
    assert_eq!(submit(&mut db, c, p, now, &[]), Err(StatusCode::GONE));
    assert_eq!(totals(&db), (1, 1, 1, 120));
    submit(
        &mut db,
        cred(2),
        packet(4, 1, now, "customs", None),
        now,
        &[],
    )
    .unwrap();
    assert_eq!(totals(&db), (2, 1, 1, 240));
    let n: i64 = db
        .query_row("SELECT count(*) FROM staged_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2);
}
#[test]
fn keys_rotate_sealed_archive_has_no_tokens_and_old_retries_gone() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let day = 20818;
    let c = cred(1);
    {
        let tx = db.transaction().unwrap();
        let a = cohort_slot(&tx, &day_period(day), c).unwrap();
        let b = cohort_slot(&tx, &day_period(day + 1), c).unwrap();
        assert_ne!(a, b);
        assert_eq!(a, cohort_slot(&tx, &day_period(day), c).unwrap());
        tx.commit().unwrap();
    }
    submit(&mut db, c, packet(1, 1, day, "customs", Some(0)), day, &[]).unwrap();
    submit(&mut db, c, packet(1, 2, day, "customs", Some(3)), day, &[]).unwrap();
    submit(
        &mut db,
        cred(2),
        packet(2, 1, day, "customs", Some(1)),
        day,
        &[],
    )
    .unwrap();
    finalize(&mut db, day + 70).unwrap();
    finalize(&mut db, day + 70).unwrap();
    assert_eq!(totals(&db), (2, 4, 2, 240));
    for table in ["period_keys", "staged_events", "week_pending"] {
        let n: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
    assert_eq!(
        submit(
            &mut db,
            c,
            packet(1, 2, day, "customs", Some(3)),
            day + 70,
            &[]
        ),
        Err(StatusCode::GONE)
    );
    let count:i64=db.query_row("SELECT sum(installations) FROM rank_hist WHERE kind='day' AND first_day=?1 AND mode=1 AND map=2 AND role=1 AND metric='kills' AND value>1",[day],|r|r.get(0)).unwrap();
    assert_eq!(count + 1, 2);
    archive_projection(&db, day + 70, 5).unwrap();
    let tables = db
        .prepare("SELECT name FROM archive.sqlite_master WHERE type='table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        tables,
        ["daily_totals", "extra_totals", "metadata", "rank_hist"]
    );
    for table in tables {
        let names = db
            .prepare(&format!("PRAGMA archive.table_info({table})"))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(!names.iter().any(|x| {
            [
                "event_id",
                "credential_id",
                "token",
                "slot",
                "secret",
                "fingerprint",
            ]
            .contains(&x.as_str())
        }));
    }
    let rank:i64=db.query_row("SELECT coalesce(sum(installations),0) FROM archive.rank_hist WHERE kind='day' AND first_day=?1 AND mode=1 AND map=2 AND role=0 AND metric='raids'",[day],|r|r.get(0)).unwrap();
    assert_eq!(rank, 0);
}
#[test]
fn activity_is_separate_and_counts_distinct_receipt_days() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(ACTIVITY).unwrap();
    let c = cred(1);
    let day = 20818;
    activity(&mut db, c, day, true, false).unwrap();
    activity(&mut db, c, day, true, false).unwrap();
    activity(&mut db, c, day, false, true).unwrap();
    activity(&mut db, c, day, false, true).unwrap();
    activity(&mut db, cred(2), day, true, false).unwrap();
    activity(&mut db, c, day + 1, false, false).unwrap();
    let row:(i64,i64,i64)=db.query_row("SELECT new_registrations,active_installations,uploading_installations FROM activity_daily WHERE day=?1",[day],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(row, (2, 2, 1));
    let row:(i64,i64,i64)=db.query_row("SELECT new_registrations,active_installations,uploading_installations FROM activity_daily WHERE day=?1",[day+1],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(row, (0, 1, 0));
    let tables:i64=db.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('staged_events','daily_totals','rank_hist','cohort_totals')",[],|r|r.get(0)).unwrap();
    assert_eq!(tables, 0);
}

// Local-only HTTP harness for the exact proposed wire. It deliberately omits
// public read/delete routes and production config; this is not new live ingress.
#[derive(Clone)]
struct LocalHttp {
    registry: PathBuf,
    aggregate: PathBuf,
    gate: Arc<Semaphore>,
    cycles: Arc<Vec<CycleSpec>>,
    store: Option<Arc<super::gate::PilotStore>>,
    trusted: Arc<String>,
    proxy_key: Option<[u8; 32]>,
    quota: QuotaPolicy,
}
fn local_open(path: &Path) -> R<Connection> {
    let db = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(unavailable)?;
    db.busy_timeout(Duration::from_millis(500))
        .map_err(unavailable)?;
    db.pragma_update(None, "synchronous", "FULL")
        .map_err(unavailable)?;
    db.pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    // No raw SQLite sort/temporary files on an unprotected OS temp
    // volume outside the bounded pilot or encrypted owner vault.
    memory_temp_store(&db)?;
    Ok(db)
}
#[allow(deprecated)]
fn verify_registry(db: &Connection, c: Credential) -> R<()> {
    pilot_registry_state(db)?;
    let found: Option<Vec<u8>> = db
        .query_row(
            "SELECT hash FROM registrations WHERE credential_id=?1",
            [c.id.as_slice()],
            |r| r.get(0),
        )
        .optional()
        .map_err(unavailable)?;
    if let Some(hash) = found
        && hash.len() == 32
        && ring::constant_time::verify_slices_are_equal(&hash, &c.hash).is_ok()
    {
        return Ok(());
    }
    Err(StatusCode::UNAUTHORIZED)
}
async fn local_job<F>(a: LocalHttp, c: Credential, f: F) -> Response
where
    F: FnOnce(&mut Connection, &mut Connection, Credential, i64, bool) -> R<()> + Send + 'static,
{
    let Ok(Ok(permit)) =
        tokio::time::timeout(Duration::from_secs(2), a.gate.clone().acquire_owned()).await
    else {
        return (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "2")]).into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let _lease = match &a.store {
            Some(s) => Some(s.acquire()?),
            None => {
                #[cfg(not(test))]
                return Err(StatusCode::SERVICE_UNAVAILABLE);
                #[cfg(test)]
                None
            }
        };
        let mut registry = local_open(&a.registry)?;
        let mut aggregate = local_open(&a.aggregate)?;
        let now = crate::now_ms();
        let today = now.div_euclid(DAY);
        erase::require_idle(&aggregate, &registry)?;
        let (_, blocked) = pilot_registry_state(&registry)?;
        if today < last_activity_day(&registry)? || today < blocked {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let enrollment_allowed = if let Some(s) = &a.store {
            s.admit(&mut registry, &mut aggregate, now)?
        } else {
            true
        };
        let result = f(
            &mut registry,
            &mut aggregate,
            c,
            now.div_euclid(DAY),
            enrollment_allowed,
        );
        if let Some(s) = &a.store {
            s.intake_postcheck()?;
        }
        result
    })
    .await;
    let mut response = match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) if e == StatusCode::TOO_MANY_REQUESTS => {
            // Durable per-day quotas (including restored-day enrollment): retry no
            // earlier than the next UTC day. Middleware minute limits retain
            // their separate 60-second Retry-After.
            let wait = 86400 - crate::now_ms().div_euclid(1000).rem_euclid(86400);
            (e, [("retry-after", wait.to_string())]).into_response()
        }
        Ok(Err(e)) if e == StatusCode::SERVICE_UNAVAILABLE => {
            (e, [("retry-after", "2")]).into_response()
        }
        Ok(Err(e)) => e.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}
async fn local_register(
    State(a): State<LocalHttp>,
    Extension(c): Extension<Credential>,
    Json(v): Json<Version>,
) -> Response {
    if v.version != 3 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let quota = a.quota;
    local_job(a, c, move |r, _, c, day, allowed| {
        activity_with_policy(r, c, day, true, false, allowed, quota)
    })
    .await
}
async fn local_activity(
    State(a): State<LocalHttp>,
    Extension(c): Extension<Credential>,
    Json(v): Json<Version>,
) -> Response {
    if v.version != 3 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    local_job(a, c, |r, _, c, day, _| activity(r, c, day, false, false)).await
}
fn ingest_raids(
    registry: &mut Connection,
    stage: &mut Connection,
    c: Credential,
    p: Packet,
    day: i64,
    cycles: &[CycleSpec],
    quota: QuotaPolicy,
) -> R<()> {
    verify_registry(registry, c)?;
    if erase::credential_retired(registry, &c.id, day)? {
        return Err(StatusCode::UNAUTHORIZED);
    }
    submit_with_policy(stage, c, p, day, cycles, quota)?;
    activity(registry, c, day, false, true)
}
async fn local_raids(
    State(a): State<LocalHttp>,
    Extension(c): Extension<Credential>,
    Json(p): Json<Packet>,
) -> Response {
    let cycles = a.cycles.clone();
    let quota = a.quota;
    local_job(a, c, move |r, d, c, day, _| {
        ingest_raids(r, d, c, p, day, &cycles, quota)
    })
    .await
}
async fn reject_query(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    if req.uri().query().is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    next.run(req).await
}
#[cfg(test)]
fn local_router(a: LocalHttp) -> Router {
    local_routes(a, true, false)
}
fn local_routes(a: LocalHttp, intake: bool, privacy: bool) -> Router {
    let admission = Admission {
        admission: Arc::new(Semaphore::new(32)),
        limits: Arc::new(Mutex::new(Limits::new())),
        proxy_key: a.proxy_key,
    };
    let trusted = a.trusted.clone();
    let mut routes = Router::new();
    if intake {
        routes = routes
            .route("/api/app/v3/register", post(local_register))
            .route("/api/app/v3/activity", post(local_activity))
            .route("/api/app/v3/raids", post(local_raids));
    }
    if privacy {
        routes = routes.route("/api/app/v3/privacy/confirm", post(rights::local_confirm));
    }
    routes
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .route_layer(axum::middleware::from_fn_with_state(
            (admission, trusted),
            admit,
        ))
        .route_layer(axum::middleware::from_fn(reject_query))
        .with_state(a)
}
#[tokio::test]
#[ignore = "external synthetic v3 client only; no production API"]
async fn anonymous_v3_external_loopback() {
    let root =
        PathBuf::from(std::env::var_os("APP_V3_EXTERNAL_QA_ROOT").expect("new test root required"));
    assert!(root.is_absolute() && root.file_name().unwrap() == "private-v3-loopback");
    std::fs::create_dir(&root).expect("must be new isolated folder");
    let registry = root.join("activity-synthetic.db");
    let aggregate = root.join("aggregate-synthetic.db");
    for (path, schema) in [(&registry, ACTIVITY), (&aggregate, STAGE)] {
        let db = Connection::open(path).unwrap();
        db.execute_batch(schema).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.pragma_update(None, "secure_delete", "ON").unwrap();
    }
    // Explicit, ignored, fresh synthetic fixture; never a production route.
    let privacy = std::env::var("APP_V3_EXTERNAL_QA_PRIVACY").as_deref() == Ok("1");
    if privacy {
        let mut r = Connection::open(&registry).unwrap();
        r.execute(
            "INSERT INTO registry_control VALUES(1,randomblob(16),0)",
            [],
        )
        .unwrap();
        let cases = rights::synthetic_cases(&mut r).unwrap();
        std::fs::write(
            root.join("synthetic-privacy-cases.json"),
            serde_json::to_vec(&cases).unwrap(),
        )
        .unwrap();
    }
    let state = LocalHttp {
        registry,
        aggregate,
        gate: Arc::new(Semaphore::new(1)),
        cycles: Arc::new(Vec::new()),
        store: None,
        trusted: Arc::new("x-real-ip".into()),
        proxy_key: None,
        quota: QuotaPolicy::maximum(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::fs::write(root.join("url.txt"), &url).unwrap();
    println!("V3_SYNTHETIC_BACKEND_READY {url}");
    axum::serve(listener, local_routes(state, true, privacy))
        .with_graceful_shutdown(async move {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(600) && !root.join("stop").exists() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .unwrap();
}

/// Explicit test-binary-only guards for a real dedicated synthetic filesystem.
/// Never a production operator subcommand or a production web route.
#[cfg(all(test, unix))]
fn actual_qa_root(expected: &str) -> PathBuf {
    assert_eq!(std::env::var("APP_V3_ACTUAL_QA").as_deref(), Ok("1"));
    for name in [
        "APP_ANONYMOUS_V3_ENABLED",
        "APP_ANONYMOUS_V3_PILOT_APPROVED",
        "APP_V3_PROXY_VERIFIED",
        "APP_V3_PRIVACY_CONTACT_ENABLED",
        "APP_V3_ERASURE_OPERATOR_ENABLED",
    ] {
        assert_ne!(
            std::env::var(name).as_deref(),
            Ok("1"),
            "real rollout must stay OFF"
        );
    }
    let root =
        PathBuf::from(std::env::var_os("APP_V3_ACTUAL_QA_ROOT").expect("explicit synthetic root"));
    assert!(matches!(
        expected,
        "/srv/tarkov-app-v3/synthetic" | "/srv/tarkov-app-v3/synthetic-http"
    ));
    assert_eq!(root, Path::new(expected));
    assert_eq!(
        super::gate::private_root(&root).expect("private synthetic root"),
        root
    );
    root
}
#[cfg(all(test, unix))]
#[tokio::test]
#[ignore = "actual dedicated VPS synthetic proof, no public or production router"]
async fn actual_dedicated_synthetic_loopback() {
    let root = actual_qa_root("/srv/tarkov-app-v3/synthetic-http");
    let store = super::gate::PilotStore::open(&root).expect("actual cap and pinned authority");
    let proxy =
        hex::<32>(&std::env::var("APP_V3_SYNTHETIC_PROXY_KEY").expect("fresh synthetic proxy key"))
            .expect("bounded synthetic auth");
    let control = root.join("qa-loopback-control");
    private_new_dir(&control).unwrap();
    {
        let _lease = store.acquire().unwrap();
        let st = local_open(&store.stage()).unwrap();
        let mut rg = local_open(&store.registry()).unwrap();
        store.identity(&rg, &st).unwrap();
        erase::require_idle(&st, &rg).unwrap();
        let cases = rights::synthetic_cases(&mut rg).unwrap();
        operator::fresh_file(
            &control.join("synthetic-cases.json"),
            &serde_json::to_vec(&cases).unwrap(),
        )
        .unwrap();
    }
    let state = LocalHttp {
        registry: store.registry(),
        aggregate: store.stage(),
        gate: Arc::new(Semaphore::new(1)),
        cycles: Arc::new(Vec::new()),
        store: Some(Arc::new(store)),
        trusted: Arc::new("x-real-ip".into()),
        proxy_key: Some(proxy),
        quota: QuotaPolicy::maximum(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    operator::fresh_file(&control.join("url.txt"), url.as_bytes()).unwrap();
    println!("V3_ACTUAL_SYNTHETIC_READY {url}");
    axum::serve(listener, local_routes(state, true, true))
        .with_graceful_shutdown(async move {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(600) && !control.join("stop").exists() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .unwrap();
}
#[test]
fn malformed_private_payload_and_cutoff_fail_closed() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let day = 20818;
    let c = cred(1);
    let mut private = serde_json::to_value(packet(1, 1, day, "customs", Some(0))).unwrap();
    private["raids"][0]["started_at"] = json!(day * DAY + 123456);
    assert!(serde_json::from_value::<Packet>(private).is_err());
    let mut private = serde_json::to_value(packet(1, 1, day, "customs", Some(0))).unwrap();
    private["raids"][0]["stats"]["victimName"] = json!("must-not-be-sent");
    assert!(serde_json::from_value::<Packet>(private).is_err());
    assert_eq!(
        submit(
            &mut db,
            c,
            packet(1, 1, day, "invented-map-private-name", Some(0)),
            day,
            &[]
        ),
        Err(StatusCode::BAD_REQUEST)
    );
    assert_eq!(
        submit(
            &mut db,
            c,
            packet(1, 1, day + 1, "customs", Some(0)),
            day,
            &[]
        ),
        Err(StatusCode::BAD_REQUEST)
    );
    assert_eq!(
        submit(
            &mut db,
            c,
            packet(1, 1, day - GRACE - 1, "customs", Some(0)),
            day,
            &[]
        ),
        Err(StatusCode::GONE)
    );
    assert_eq!(totals(&db), (0, 0, 0, 0));
    submit(
        &mut db,
        c,
        packet(1, 1, day - GRACE, "unknown", Some(0)),
        day,
        &[],
    )
    .unwrap();
    assert_eq!(totals(&db), (1, 0, 1, 120));
}
#[cfg(test)]
fn synthetic_credential(i: u32) -> Credential {
    let mut id = [0u8; 16];
    id[..4].copy_from_slice(&i.to_le_bytes());
    Credential {
        id,
        hash: Sha256::digest(i.to_be_bytes()).into(),
    }
}
#[cfg(test)]
fn pilot_packet(id: u32, rev: u64, day: i64, kills: u32) -> Packet {
    let mut p = packet(1, rev, day, "woods", Some(kills));
    p.raids[0].id = format!("{id:064x}");
    p
}
#[cfg(test)]
fn pilot_batch(first: u32, count: u32, rev: u64, day: i64) -> Packet {
    let mut p = Packet {
        version: 3,
        raids: Vec::new(),
    };
    for id in first..first + count {
        p.raids
            .extend(pilot_packet(id, rev, day, rev as u32 - 1).raids);
    }
    p
}
#[cfg(test)]
fn receipt_counts(db: &Connection, day: i64) -> (i64, i64, i64) {
    db.query_row(
        "SELECT accepted,new_raids,corrections FROM receipt_totals WHERE day=?1",
        [day],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .unwrap()
    .unwrap_or((0, 0, 0))
}
#[test]
fn accepted_receipt_quota_is_atomic_and_retries_cost_no_extra() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    fn submit(
        db: &mut Connection,
        c: Credential,
        p: Packet,
        day: i64,
        cycles: &[CycleSpec],
    ) -> R<()> {
        submit_with_policy(
            db,
            c,
            p,
            day,
            cycles,
            QuotaPolicy {
                registrations: 100,
                new_raids: 1000,
                corrections: 1000,
            },
        )
    }
    let day = 20818;
    for i in 0..10u32 {
        let count = if i == 9 { 99 } else { 100 };
        submit(
            &mut db,
            cred(i as u8 + 1),
            pilot_batch(1 + i * 100, count, 1, day),
            day,
            &[],
        )
        .unwrap();
    }
    assert_eq!(receipt_counts(&db, day), (999, 999, 0));
    // Mixed over-bound batch rolls back in full, even though its first fact could fit.
    assert_eq!(
        submit(&mut db, cred(10), pilot_batch(1000, 2, 1, day), day, &[]),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    assert_eq!(totals(&db).0, 999);
    submit(&mut db, cred(10), pilot_packet(1000, 1, day, 0), day, &[]).unwrap();
    assert_eq!(receipt_counts(&db, day), (1000, 1000, 0));
    assert_eq!(
        submit(&mut db, cred(11), pilot_packet(1001, 1, day, 0), day, &[]),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    submit(&mut db, cred(10), pilot_packet(1000, 1, day, 0), day, &[]).unwrap();
    // Corrections have their own budget: 1000 at an exhausted new-raid limit.
    for i in 0..10u32 {
        submit(
            &mut db,
            cred(i as u8 + 1),
            pilot_batch(1 + i * 100, 100, 2, day),
            day,
            &[],
        )
        .unwrap();
    }
    assert_eq!(receipt_counts(&db, day), (2000, 1000, 1000));
    assert_eq!(totals(&db), (1000, 1000, 1000, 120000));
    submit(&mut db, cred(1), pilot_packet(1, 2, day, 1), day, &[]).unwrap();
    assert_eq!(
        submit(&mut db, cred(1), pilot_packet(1, 3, day, 2), day, &[]),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    assert_eq!(receipt_counts(&db, day), (2000, 1000, 1000));
    // Receipt day differs from raid day. New UTC day opens a fresh budget;
    // cleanup never re-opens a prior day on backward clock movement.
    finalize(&mut db, day + 1).unwrap();
    assert_eq!(receipt_counts(&db, day), (0, 0, 0));
    assert_eq!(
        submit(&mut db, cred(1), pilot_packet(1, 3, day, 2), day, &[]),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    submit(&mut db, cred(1), pilot_packet(1, 3, day, 2), day + 1, &[]).unwrap();
    submit(
        &mut db,
        cred(11),
        pilot_packet(1001, 1, day, 0),
        day + 1,
        &[],
    )
    .unwrap();
    assert_eq!(receipt_counts(&db, day + 1), (2, 1, 1));
}
#[test]
fn quota_config_can_only_lower_absolute_limits_and_replay_stays_free() {
    for invalid in ["", "0", "-1", "5001", "NaN", " 1"] {
        assert_eq!(
            QuotaPolicy::bound(Some(invalid), MAX_DAILY_NEW_RAIDS),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
    }
    assert_eq!(QuotaPolicy::bound(None, MAX_DAILY_NEW_RAIDS).unwrap(), 5000);
    assert_eq!(
        QuotaPolicy::bound(Some("1"), MAX_DAILY_NEW_RAIDS).unwrap(),
        1
    );
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let mut reg = Connection::open_in_memory().unwrap();
    reg.execute_batch(ACTIVITY).unwrap();
    let day = 20818;
    let low = QuotaPolicy {
        registrations: 1,
        new_raids: 1,
        corrections: 1,
    };
    for i in 1..=2 {
        activity(&mut reg, cred(i), day, true, false).unwrap();
        submit(
            &mut db,
            cred(i),
            pilot_packet(i as u32, 1, day, 0),
            day,
            &[],
        )
        .unwrap();
    }
    activity_with_policy(&mut reg, cred(1), day, true, false, true, low).unwrap();
    assert_eq!(
        activity_with_policy(&mut reg, cred(3), day, true, false, true, low),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    submit_with_policy(&mut db, cred(1), pilot_packet(1, 1, day, 0), day, &[], low).unwrap();
    assert_eq!(
        submit_with_policy(&mut db, cred(2), pilot_packet(3, 1, day, 0), day, &[], low),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    submit_with_policy(&mut db, cred(1), pilot_packet(1, 2, day, 1), day, &[], low).unwrap();
    assert_eq!(
        submit_with_policy(&mut db, cred(2), pilot_packet(2, 2, day, 1), day, &[], low),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    assert_eq!(receipt_counts(&db, day), (3, 2, 1));
}
#[test]
fn absolute_quota_ceilings_match_schema_and_are_daily_not_lifetime() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let mut reg = Connection::open_in_memory().unwrap();
    reg.execute_batch(ACTIVITY).unwrap();
    let day = 20818;
    for i in 1..=MAX_DAILY_REGISTRATIONS as u32 {
        activity(&mut reg, synthetic_credential(i), day, true, false).unwrap();
    }
    let next = synthetic_credential(MAX_DAILY_REGISTRATIONS as u32 + 1);
    assert_eq!(
        activity(&mut reg, next, day, true, false),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    activity(&mut reg, next, day + 1, true, false).unwrap();
    assert_eq!(
        pilot_registry_state(&reg).unwrap(),
        (MAX_DAILY_REGISTRATIONS + 1, -1)
    );
    for n in 0..MAX_DAILY_NEW_RAIDS as u32 / 100 {
        submit(
            &mut db,
            synthetic_credential(n),
            pilot_batch(n * 100 + 1, 100, 1, day),
            day,
            &[],
        )
        .unwrap();
    }
    assert_eq!(
        receipt_counts(&db, day),
        (MAX_DAILY_NEW_RAIDS, MAX_DAILY_NEW_RAIDS, 0)
    );
    assert_eq!(
        submit(
            &mut db,
            synthetic_credential(1001),
            pilot_packet(MAX_DAILY_NEW_RAIDS as u32 + 1, 1, day, 0),
            day,
            &[]
        ),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    for n in 0..MAX_DAILY_CORRECTIONS as u32 / 100 {
        submit(
            &mut db,
            synthetic_credential(n),
            pilot_batch(n * 100 + 1, 100, 2, day),
            day,
            &[],
        )
        .unwrap();
    }
    assert_eq!(
        receipt_counts(&db, day),
        (
            MAX_DAILY_NEW_RAIDS + MAX_DAILY_CORRECTIONS,
            MAX_DAILY_NEW_RAIDS,
            MAX_DAILY_CORRECTIONS
        )
    );
    assert_eq!(
        submit(
            &mut db,
            synthetic_credential(0),
            pilot_packet(1, 3, day, 2),
            day,
            &[]
        ),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    submit(
        &mut db,
        synthetic_credential(0),
        pilot_packet(1, 2, day, 1),
        day,
        &[],
    )
    .unwrap();
    assert_eq!(totals(&db).0, MAX_DAILY_NEW_RAIDS);
    assert!(
        db.execute(
            "UPDATE receipt_totals SET new_raids=?,accepted=accepted+1",
            [MAX_DAILY_NEW_RAIDS + 1]
        )
        .is_err()
    );
    assert!(
        reg.execute(
            "UPDATE activity_daily SET new_registrations=? WHERE day=?",
            params![MAX_DAILY_REGISTRATIONS + 1, day]
        )
        .is_err()
    );
}
#[test]
fn registration_bound_and_wrong_credential_are_fail_closed() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(ACTIVITY).unwrap();
    let day = 20818;
    let c = cred(1);
    activity(&mut db, c, day, true, false).unwrap();
    let wrong = Credential {
        id: c.id,
        hash: [8; 32],
    };
    assert_eq!(verify_registry(&db, wrong), Err(StatusCode::UNAUTHORIZED));
    assert_eq!(
        activity(&mut db, wrong, day, false, true),
        Err(StatusCode::UNAUTHORIZED)
    );
    // Disk enrollment stop blocks only a new registration; an existing key and
    // its acknowledgement (including lost ACK repeat) remain usable.
    activity_with_enrollment(&mut db, c, day, true, false, false).unwrap();
    assert_eq!(
        activity_with_enrollment(&mut db, cred(2), day, true, false, false),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    for i in 2..=101 {
        activity(&mut db, cred(i), day, true, false).unwrap();
    }
    assert_eq!(pilot_registry_state(&db).unwrap(), (101, -1));
    activity(&mut db, c, day + 3, true, false).unwrap();
    assert_eq!(verify_registry(&db, cred(101)), Ok(()));
    // Expiration removes temporary credentials, not the aggregate count.
    // Re-registering after 90 idle days is a new registration, not a new person.
    assert_eq!(expire_inactive(&db, day + 94).unwrap(), 101);
    assert_eq!(pilot_registry_state(&db).unwrap(), (101, -1));
    activity(&mut db, cred(1), day + 94, true, false).unwrap();
    assert_eq!(pilot_registry_state(&db).unwrap(), (102, -1));
    assert_eq!(
        activity(&mut db, cred(2), day + 93, true, false),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    // Inconsistent permanent admission scalar/count evidence is a fail-closed fault.
    db.execute("UPDATE activity_daily SET new_registrations=0", [])
        .unwrap();
    assert_eq!(
        activity(&mut db, cred(102), day + 94, true, false),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
}
#[test]
fn pilot_counters_survive_restart_and_concurrent_last_slot() {
    let root = std::env::temp_dir().join(format!(
        "tarkov-v3-pilot-boundary-{}-{}",
        std::process::id(),
        crate::now_ms()
    ));
    std::fs::create_dir(&root).unwrap();
    let reg = root.join("activity.db");
    let stage = root.join("stage.db");
    fn submit(
        db: &mut Connection,
        c: Credential,
        p: Packet,
        day: i64,
        cycles: &[CycleSpec],
    ) -> R<()> {
        submit_with_policy(
            db,
            c,
            p,
            day,
            cycles,
            QuotaPolicy {
                registrations: 100,
                new_raids: 1000,
                corrections: 1000,
            },
        )
    }
    let day = 20818;
    {
        let mut r = Connection::open(&reg).unwrap();
        r.execute_batch(ACTIVITY).unwrap();
        // Include registry continuity row as the real store does.
        r.execute(
            "INSERT INTO registry_control VALUES(1,randomblob(16),0)",
            [],
        )
        .unwrap();
        for i in 1..=99 {
            activity(&mut r, cred(i), day, true, false).unwrap();
        }
        let mut d = Connection::open(&stage).unwrap();
        d.execute_batch(STAGE).unwrap();
        for i in 0..10u32 {
            submit(
                &mut d,
                cred(i as u8 + 1),
                pilot_batch(1 + i * 100, if i == 9 { 99 } else { 100 }, 1, day),
                day,
                &[],
            )
            .unwrap();
        }
    }
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let handles: Vec<_> = (100..102u8)
        .map(|id| {
            let b = barrier.clone();
            let p = reg.clone();
            std::thread::spawn(move || {
                let mut r = Connection::open(p).unwrap();
                r.busy_timeout(Duration::from_secs(10)).unwrap();
                b.wait();
                activity_with_policy(
                    &mut r,
                    cred(id),
                    day,
                    true,
                    false,
                    true,
                    QuotaPolicy {
                        registrations: 100,
                        ..QuotaPolicy::maximum()
                    },
                )
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| **r == Err(StatusCode::TOO_MANY_REQUESTS))
            .count(),
        1
    );
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let handles: Vec<_> = (1000..1002u32)
        .map(|id| {
            let b = barrier.clone();
            let p = stage.clone();
            std::thread::spawn(move || {
                let mut d = Connection::open(p).unwrap();
                d.busy_timeout(Duration::from_secs(10)).unwrap();
                b.wait();
                submit(&mut d, cred(11), pilot_packet(id, 1, day, 0), day, &[])
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| **r == Err(StatusCode::TOO_MANY_REQUESTS))
            .count(),
        1
    );
    {
        let mut r = Connection::open(&reg).unwrap();
        let mut d = Connection::open(&stage).unwrap();
        assert_eq!(pilot_registry_state(&r).unwrap(), (100, -1));
        assert_eq!(receipt_counts(&d, day), (1000, 1000, 0));
        assert_eq!(totals(&d).0, 1000);
        restrict_recovered_pilot(&mut d, &r, (day + 1) * DAY).unwrap();
        assert_eq!(pilot_registry_state(&r).unwrap(), (100, day + 1));
        assert_eq!(receipt_guard_state(&d).unwrap(), (day + 1, day + 1));
        assert_eq!(
            activity(&mut r, cred(150), day, true, false),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
        assert_eq!(
            activity(&mut r, cred(150), day + 1, true, false),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        activity(&mut r, cred(1), day + 1, true, false).unwrap();
        activity(&mut r, cred(150), day + 2, true, false).unwrap();
        assert_eq!(pilot_registry_state(&r).unwrap(), (101, day + 1));
        assert_eq!(
            submit(&mut d, cred(1), pilot_packet(1, 2, day, 1), day + 1, &[]),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        submit(&mut d, cred(1), pilot_packet(1, 1, day, 0), day + 1, &[]).unwrap();
        submit(&mut d, cred(1), pilot_packet(1, 2, day, 1), day + 2, &[]).unwrap();
        assert_eq!(receipt_counts(&d, day + 2), (1, 0, 1));
    }
    std::fs::remove_file(reg).unwrap();
    std::fs::remove_file(stage).unwrap();
    std::fs::remove_dir(root).unwrap();
}
#[test]
fn rank_from_sealed_frequency_not_identity() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    for (value, count) in [(9, 800), (10, 101), (11, 99)] {
        db.execute(
            "INSERT INTO rank_hist VALUES('week',1,7,1,2,1,'','raids',?1,?2)",
            params![value, count],
        )
        .unwrap();
    }
    let (total,greater,ties):(i64,i64,i64)=db.query_row("SELECT sum(installations),sum(CASE WHEN value>?1 THEN installations ELSE 0 END),sum(CASE WHEN value=?1 THEN installations ELSE 0 END) FROM rank_hist WHERE kind='week' AND first_day=1 AND mode=1 AND map=2 AND role=1 AND metric='raids'",[10],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!((total, greater + 1, ties), (1000, 100, 101));
}

fn expire_inactive(registry: &Connection, today: i64) -> R<usize> {
    let marker = erase::expire_pending(registry, today, true);
    registry
        .pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let tx = registry.unchecked_transaction().map_err(unavailable)?;
    let cases_deleted = rights::expire_cases(&tx, today)?;
    let markers_deleted = tx
        .execute("DELETE FROM erased_credentials WHERE until_day<?1", [today])
        .map_err(unavailable)?;
    let deleted = tx
        .execute(
            "DELETE FROM registrations WHERE coalesce(last_active,first_day)<?1",
            [today - 90],
        )
        .map_err(unavailable)?;
    if deleted + cases_deleted + markers_deleted > 0 {
        tx.execute(
            "UPDATE registry_control SET seq=seq+?1 WHERE id=1",
            [(deleted + cases_deleted + markers_deleted) as i64],
        )
        .map_err(unavailable)?;
    }
    tx.commit().map_err(unavailable)?;
    checkpoint_secure(registry)?;
    marker?;
    Ok(deleted)
}
#[test]
fn expired_activity_credentials_do_not_erase_aggregate_counts() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(ACTIVITY).unwrap();
    let day = 20818;
    let c = cred(1);
    activity(&mut db, c, day, true, false).unwrap();
    assert_eq!(expire_inactive(&db, day + 90).unwrap(), 0);
    assert_eq!(expire_inactive(&db, day + 91).unwrap(), 1);
    assert_eq!(verify_registry(&db, c), Err(StatusCode::UNAUTHORIZED));
    let n: i64 = db
        .query_row(
            "SELECT sum(new_registrations) FROM activity_daily",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn sparse_days_pool_to_non_overlapping_week_and_rank_bins_merge() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let any = 20818i64;
    let day = any - (any + 3).rem_euclid(7);
    let now = day + 1;
    for i in 1..=6u8 {
        submit(
            &mut db,
            cred(i),
            packet(
                i,
                1,
                day,
                if i <= 5 { "customs" } else { "woods" },
                Some(i as u32),
            ),
            now,
            &[],
        )
        .unwrap();
    }
    submit(
        &mut db,
        cred(1),
        packet(20, 1, day + 1, "woods", Some(1)),
        now,
        &[],
    )
    .unwrap();
    finalize(&mut db, day + 80).unwrap();
    archive_projection(&db, day + 80, 5).unwrap();
    let rows=db.prepare("SELECT kind,first_day,last_day,level,mode,map,role,contributors,raids FROM archive.daily_totals").unwrap().query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?,r.get::<_,i64>(8)?))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(rows, [("week".into(), day, day + 6, 1, 0, 0, 0, 6, 7)]);
    let tiny:i64=db.query_row("SELECT count(*) FROM archive.rank_hist WHERE installations<5 OR mode<>0 OR map<>0 OR role<>0 OR kind<>'week'",[],|r|r.get(0)).unwrap();
    assert_eq!(tiny, 0);
    let merged:i64=db.query_row("SELECT count(*) FROM archive.rank_hist WHERE map=0 AND kind='week' AND metric='kills' AND high>low AND installations>=5",[],|r|r.get(0)).unwrap();
    assert!(merged > 0);
    let old_week = db
        .query_row("SELECT sum(raids) FROM archive.daily_totals", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(old_week, 7);
}
#[test]
fn sparse_map_cells_merge_to_single_day_mode_partition() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let any = 20818i64;
    let day = any - (any + 3).rem_euclid(7);
    for i in 1..=6u8 {
        submit(
            &mut db,
            cred(i),
            packet(i, 1, day, if i <= 5 { "customs" } else { "woods" }, Some(1)),
            day,
            &[],
        )
        .unwrap();
    }
    finalize(&mut db, day + 80).unwrap();
    archive_projection(&db, day + 80, 5).unwrap();
    let row: (String, i64, i64, i64, i64, i64) = db
        .query_row(
            "SELECT kind,level,mode,map,contributors,raids FROM archive.daily_totals",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(row, ("day".into(), 2, 1, 0, 6, 6));
    let n: i64 = db
        .query_row("SELECT count(*) FROM archive.daily_totals", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(n, 1);
    let residual:i64=db.query_row("SELECT count(*) FROM archive.rank_hist WHERE map<>0 OR role<>0 OR mode<>1 OR kind<>'day'",[],|r|r.get(0)).unwrap();
    assert_eq!(residual, 0);
    let residual:i64=db.query_row("SELECT count(*) FROM archive.extra_totals WHERE map<>0 OR role<>0 OR mode<>1 OR kind<>'day'",[],|r|r.get(0)).unwrap();
    assert_eq!(residual, 0);
}
#[test]
fn seasonal_bounds_immutable_and_seal_resists_clock_rollback() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let day = 20818;
    let c = cred(1);
    let season = CycleSpec {
        id: "untar-control-s2".into(),
        first: day - 10,
        last: day + 10,
    };
    let seasonal = |rev| {
        let mut b = packet(1, rev, day, "customs", Some(rev as u32));
        b.raids[0].mode = Some("seasonal".into());
        b
    };
    submit(&mut db, c, seasonal(1), day, std::slice::from_ref(&season)).unwrap();
    let cycle: String = db
        .query_row("SELECT cycle FROM staged_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cycle, season.id);
    let changed = CycleSpec {
        last: day + 11,
        ..season.clone()
    };
    assert_eq!(
        submit(&mut db, c, seasonal(2), day, std::slice::from_ref(&changed)),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(totals(&db), (1, 1, 1, 120));
    submit(&mut db, c, seasonal(2), day, std::slice::from_ref(&season)).unwrap();
    assert_eq!(totals(&db), (1, 2, 1, 120));
    finalize(&mut db, day + 71).unwrap();
    // The durable receipt clock floor refuses rollback temporarily rather
    // than telling a client to discard a revision using an untrusted clock.
    assert_eq!(
        submit(&mut db, c, seasonal(2), day, std::slice::from_ref(&season)),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(
        submit(
            &mut db,
            c,
            seasonal(2),
            day + 71,
            std::slice::from_ref(&season)
        ),
        Err(StatusCode::GONE)
    );
    let n: i64 = db
        .query_row("SELECT count(*) FROM period_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    let n: i64 = db
        .query_row(
            "SELECT count(*) FROM rank_hist WHERE kind='day' AND cycle='untar-control-s2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(n > 0);
}

#[test]
fn weapon_hit_faction_party_and_levels_correct_then_suppress_rare_categories() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let any = 20818i64;
    let day = any - (any + 3).rem_euclid(7);
    let codes: Vec<_> = include_str!("../telemetry_weapons_v1.txt")
        .lines()
        .take(2)
        .collect();
    assert_eq!(codes.len(), 2);
    let make = |i: u8, rev: u64, common: bool, party: bool| -> Packet {
        serde_json::from_value(json!({"version":3,"raids":[{"id":format!("{i:02x}").repeat(32),"revision":rev,"day":day,"map":"customs","mode":"regular","role":"pmc","outcome":if i==1{"killed"}else{"survived"},"duration_seconds":120,"in_party":party,"stats":{"kills":1,"shots":if common{None}else{Some(3)},"hits":2,"damage":40,"xp":100,"pmc_level":30,"headshots":0,"xp_parts":{"combat":30},"fatal_hit":if i==1{Some(if common{"thorax"}else{"head"})}else{None},"victims":[{"faction":"USEC","count":1}],"details":[{"index":1,"weapon":if common{codes[1]}else{codes[0]},"hit":if common{"thorax"}else{"head"},"distance_dm":100,"faction":"USEC"}]}}]})).unwrap()
    };
    submit(&mut db, cred(1), make(1, 1, false, true), day, &[]).unwrap();
    let old: i64 = db
        .query_row(
            "SELECT value FROM daily_extra WHERE metric='kill_weapon' AND bucket=?1",
            [codes[0]],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old, 1);
    submit(&mut db, cred(1), make(1, 2, true, false), day, &[]).unwrap();
    let old: i64 = db
        .query_row(
            "SELECT count(*) FROM daily_extra WHERE metric='kill_weapon' AND bucket=?1",
            [codes[0]],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old, 0);
    let party: (i64, i64) = db
        .query_row(
            "SELECT observations,value FROM daily_extra WHERE metric='in_party'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(party, (1, 0));
    let shots: i64 = db
        .query_row(
            "SELECT count(*) FROM daily_extra WHERE metric='shots'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(shots, 0);
    for i in 2..=6 {
        submit(&mut db, cred(i), make(i, 1, i <= 5, i == 6), day, &[]).unwrap();
    }
    let common: i64 = db
        .query_row(
            "SELECT value FROM daily_extra WHERE metric='kill_weapon' AND bucket=?1",
            [codes[1]],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(common, 5);
    finalize(&mut db, day + 80).unwrap();
    archive_projection(&db, day + 80, 5).unwrap();
    let leaked:i64=db.query_row("SELECT count(*) FROM archive.extra_totals WHERE metric IN ('kill_weapon','kill_weapon_known','kill_hit_zone','kill_hit_zone_known','raid_outcome','death_hit_zone','death_hit_zone_known')",[],|r|r.get(0)).unwrap();
    assert_eq!(
        leaked, 0,
        "common and rare distribution plus corresponding denominators suppressed"
    );
    let outcome: Option<i64> = db
        .query_row("SELECT survived FROM archive.daily_totals", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(outcome, None);
    for (metric, bucket, n) in [
        ("victim_faction", "USEC", 6),
        ("pmc_level_band", "21-30", 6),
        ("headshots", "", 0),
    ] {
        let stored: i64 = db
            .query_row(
                "SELECT value FROM archive.extra_totals WHERE metric=?1 AND bucket=?2",
                params![metric, bucket],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, n, "{metric}/{bucket}");
    }
    let rare_zone:i64=db.query_row("SELECT count(*) FROM archive.extra_totals WHERE (metric='kill_hit_zone' AND bucket='head') OR metric='death_hit_zone'",[],|r|r.get(0)).unwrap();
    assert_eq!(rare_zone, 0);
}

#[tokio::test]
async fn true_seasonal_http_and_physical_archive_proof() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // New synthetic-only root. No application or production storage.
    let mut random = [0u8; 16];
    SystemRandom::new().fill(&mut random).unwrap();
    let name = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let root = std::env::temp_dir().join(format!("tarkov-v3-proof-{name}"));
    std::fs::create_dir(&root).unwrap();
    let registry = root.join("activity.db");
    let stage = root.join("stage.db");
    let archived = root.join("archive.db");
    for (path, schema) in [(&registry, ACTIVITY), (&stage, STAGE)] {
        let c = Connection::open(path).unwrap();
        c.execute_batch(schema).unwrap();
        c.pragma_update(None, "journal_mode", "WAL").unwrap();
        c.pragma_update(None, "secure_delete", "ON").unwrap();
    }
    let day = crate::now_ms().div_euclid(DAY);
    let season = CycleSpec {
        id: "fixture-season".into(),
        first: day - 10,
        last: day + 10,
    };
    let state = LocalHttp {
        registry: registry.clone(),
        aggregate: stage.clone(),
        gate: Arc::new(Semaphore::new(1)),
        cycles: Arc::new(vec![season.clone()]),
        store: None,
        trusted: Arc::new("x-real-ip".into()),
        proxy_key: None,
        quota: QuotaPolicy::maximum(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, done) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        axum::serve(listener, local_router(state))
            .with_graceful_shutdown(async {
                let _ = done.await;
            })
            .await
            .unwrap();
    });
    async fn call(
        addr: std::net::SocketAddr,
        path: &str,
        i: u8,
        data: serde_json::Value,
        status: u16,
    ) {
        let token = format!(
            "{}.{}",
            format!("{i:02x}").repeat(16),
            format!("{:02x}", i + 1).repeat(32)
        );
        let body = serde_json::to_string(&data).unwrap();
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        sock.write_all(format!("POST /api/app/v3/{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(10), sock.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "{path}: {response}"
        );
        if status == 204 {
            assert_eq!(response.split("\r\n\r\n").nth(1), Some(""));
        }
    }
    let raid = |i: u8, rev: u64, kills: u32| {
        let mut v = serde_json::to_value(packet(i, rev, day, "customs", Some(kills))).unwrap();
        v["raids"][0]["mode"] = json!("seasonal");
        v["raids"][0]["cycle_id"] = json!(null);
        v
    };
    for i in 1..=5 {
        call(addr, "register", i, json!({"version":3}), 204).await;
        call(addr, "raids", i, raid(i, 1, 1), 204).await;
    }
    call(addr, "raids", 1, raid(1, 2, 2), 204).await;
    call(addr, "raids", 1, raid(1, 2, 2), 204).await;
    let mut private = raid(1, 3, 3);
    private["raids"][0]["started_at"] = json!(day * DAY + 12345);
    call(addr, "raids", 1, private, 422).await;
    stop.send(()).unwrap();
    task.await.unwrap();

    let mut db = local_open(&stage).unwrap();
    assert_eq!(totals(&db), (5, 6, 5, 600));
    let correct:i64=db.query_row("SELECT count(*) FROM staged_events WHERE cycle=?1 AND cycle_first=?2 AND cycle_last=?3",params![season.id,season.first,season.last],|r|r.get(0)).unwrap();
    assert_eq!(correct, 5);
    let sensitive: (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) = db
        .query_row(
            "SELECT event_id,day_slot,fingerprint,week_slot FROM staged_events LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let secret: Vec<u8> = db
        .query_row(
            "SELECT secret FROM period_keys WHERE kind='day' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let week_secret: Vec<u8> = db
        .query_row(
            "SELECT secret FROM period_keys WHERE kind='week' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let activity_db = local_open(&registry).unwrap();
    let active:(i64,i64,i64)=activity_db.query_row("SELECT new_registrations,active_installations,uploading_installations FROM activity_daily WHERE day=?1",[day],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(active, (5, 5, 5));
    let auth_id: Vec<u8> = activity_db
        .query_row("SELECT credential_id FROM registrations LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    drop(activity_db);

    finalize(&mut db, day + 100).unwrap();
    archive_projection(&db, day + 100, 5).unwrap();
    // VACUUM INTO creates a clean, distinct physical DB from the aggregate-only
    // projection, not a byte copy/backup of the stage pages or auth database.
    // The production atomic publication, retention and restore gate is separate.
    db.execute("VACUUM archive INTO ?1", [archived.to_str().unwrap()])
        .unwrap();
    let archive = Connection::open_with_flags(
        &archived,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .unwrap();
    assert_eq!(
        archive
            .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    {
        let mut stmt = archive
            .prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")
            .unwrap();
        let tables = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            tables,
            ["daily_totals", "extra_totals", "metadata", "rank_hist"]
        );
    }
    let counts: (i64, i64) = archive
        .query_row("SELECT sum(raids),sum(kills) FROM daily_totals", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(counts, (5, 6));
    let season_rank:i64=db.query_row("SELECT count(*) FROM rank_hist WHERE kind='day' AND cycle='fixture-season' AND installations>=5",[],|r|r.get(0)).unwrap();
    assert!(season_rank > 0);
    let season_export: i64 = archive
        .query_row(
            "SELECT count(*) FROM rank_hist WHERE kind='season:fixture-season'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        season_export, 0,
        "no overlapping season histogram in this archive partition"
    );
    let day_archive: i64 = archive
        .query_row(
            "SELECT count(*) FROM daily_totals WHERE cycle='fixture-season'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(day_archive, 1);
    let bytes = std::fs::read(&archived).unwrap();
    for marker in [
        &sensitive.0,
        &sensitive.1,
        &sensitive.2,
        &sensitive.3,
        &secret,
        &week_secret,
        &auth_id,
    ] {
        assert!(
            !bytes.windows(marker.len()).any(|x| x == marker.as_slice()),
            "temporary identifier leaked to physical archive"
        );
    }
    let carry: i64 = db
        .query_row("SELECT count(*) FROM week_pending", [], |r| r.get(0))
        .unwrap();
    assert_eq!(carry, 0);
    // SQL file and truncated WAL only; not a claim about old backups/SSD bytes.
    let clean_stage = std::fs::read(&stage).unwrap();
    for marker in [
        &sensitive.0,
        &sensitive.1,
        &sensitive.2,
        &sensitive.3,
        &secret,
        &week_secret,
    ] {
        assert!(
            !clean_stage
                .windows(marker.len())
                .any(|x| x == marker.as_slice()),
            "expired marker remains in current stage SQL file"
        );
    }
    let wal = root.join("stage.db-wal");
    if wal.exists() {
        assert_eq!(std::fs::metadata(wal).unwrap().len(), 0);
    }
    drop(archive);
    drop(db);
    // Verify independent archive can reopen with the synthetic stage closed.
    let reopen =
        Connection::open_with_flags(&archived, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(
        reopen
            .query_row("SELECT sum(raids) FROM daily_totals", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        5
    );
    drop(reopen);
    for f in [
        registry,
        stage,
        archived,
        root.join("activity.db-wal"),
        root.join("activity.db-shm"),
        root.join("stage.db-wal"),
        root.join("stage.db-shm"),
    ] {
        if f.is_file() {
            std::fs::remove_file(f).unwrap();
        }
    }
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn predetermined_bins_and_all_outcomes_never_expose_singleton_category() {
    // Observed 1/99 endpoints must not become published min/max.
    assert_eq!(
        rank_bins("kills", &[(1, 4), (99, 1)], 5),
        [(0, i64::MAX, 5)]
    );
    assert_eq!(
        rank_bins("kills", &[(1, 5), (99, 5)], 5),
        [(0, 4, 5), (5, i64::MAX, 5)]
    );
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let any = 20818i64;
    let day = any - (any + 3).rem_euclid(7);
    for (i, outcome) in ["survived", "killed", "runner", "left", "missing", "unknown"]
        .into_iter()
        .enumerate()
    {
        let mut p = packet(
            (i + 1) as u8,
            1,
            day,
            "customs",
            if i == 5 { None } else { Some(1) },
        );
        p.raids[0].outcome = Some(outcome.into());
        submit(&mut db, cred((i + 1) as u8), p, day, &[]).unwrap();
    }
    let candidates: i64 = db
        .query_row(
            "SELECT count(*) FROM daily_extra WHERE metric='raid_outcome'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(candidates, 6);
    finalize(&mut db, day + 80).unwrap();
    archive_projection(&db, day + 80, 5).unwrap();
    let values: (i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>) = db
        .query_row(
            "SELECT raids,known_outcome,survived,killed,known_kills FROM archive.daily_totals",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(values, (6, None, None, None, None));
    let leaked: i64 = db
        .query_row(
            "SELECT count(*) FROM archive.extra_totals WHERE metric='raid_outcome'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
    let partial: i64 = db
        .query_row(
            "SELECT count(*) FROM archive.rank_hist WHERE metric='kills'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(partial, 0);
}

#[test]
fn compact_codec_and_week_carry_expire_event_ids_before_week() {
    let extra = vec![
        Extra {
            metric: "raid_outcome".into(),
            bucket: "runner".into(),
            observations: 1,
            value: 1,
        },
        Extra {
            metric: "damage".into(),
            bucket: "".into(),
            observations: 1,
            value: 1234,
        },
        Extra {
            metric: "quality_ocr_version".into(),
            bucket: "7".into(),
            observations: 1,
            value: 1,
        },
    ];
    let packed = pack_extras(&extra).unwrap();
    assert_eq!(unpack_extras(&packed).unwrap(), extra);
    assert!(packed.len() < 32);
    assert!(unpack_extras(&packed[..packed.len() - 1]).is_none());
    let mut invalid = packed.clone();
    invalid[0] = 255;
    assert!(unpack_extras(&invalid).is_none());
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let any = 20818i64;
    let day = any - (any + 3).rem_euclid(7);
    for i in 1..=5u8 {
        submit(
            &mut db,
            cred(i),
            packet(i, 1, day, "customs", Some(1)),
            day + 1,
            &[],
        )
        .unwrap();
        submit(
            &mut db,
            cred(i),
            packet(i + 10, 1, day + 1, "customs", Some(2)),
            day + 1,
            &[],
        )
        .unwrap();
    }
    let redundant:i64=db.query_row("SELECT count(*) FROM sqlite_schema WHERE name IN ('cohort_totals','period_extra_cohort')",[],|r|r.get(0)).unwrap();
    assert_eq!(redundant, 0);
    finalize(&mut db, day + GRACE + 1).unwrap();
    let stage: i64 = db
        .query_row("SELECT count(*) FROM staged_events", [], |r| r.get(0))
        .unwrap();
    let carry: i64 = db
        .query_row("SELECT count(*) FROM week_pending", [], |r| r.get(0))
        .unwrap();
    assert_eq!((stage, carry), (5, 5));
    let sensitive:i64=db.query_row("SELECT count(*) FROM pragma_table_info('week_pending') WHERE name IN ('event_id','fingerprint','day_slot','revision')",[],|r|r.get(0)).unwrap();
    assert_eq!(sensitive, 0);
    assert_eq!(
        submit(
            &mut db,
            cred(1),
            packet(1, 2, day, "customs", Some(5)),
            day + GRACE + 1,
            &[]
        ),
        Err(StatusCode::GONE)
    );
    // Tuesday remains at exact grace boundary while Monday is in weekly carry.
    submit(
        &mut db,
        cred(1),
        packet(11, 2, day + 1, "customs", Some(3)),
        day + GRACE + 1,
        &[],
    )
    .unwrap();
    submit(
        &mut db,
        cred(1),
        packet(11, 2, day + 1, "customs", Some(3)),
        day + GRACE + 1,
        &[],
    )
    .unwrap();
    finalize(&mut db, day + GRACE + 1).unwrap();
    let carry: i64 = db
        .query_row("SELECT count(*) FROM week_pending", [], |r| r.get(0))
        .unwrap();
    assert_eq!(carry, 5);
    finalize(&mut db, day + GRACE + 7).unwrap();
    let stage: i64 = db
        .query_row("SELECT count(*) FROM staged_events", [], |r| r.get(0))
        .unwrap();
    let carry: i64 = db
        .query_row("SELECT count(*) FROM week_pending", [], |r| r.get(0))
        .unwrap();
    let week:(i64,i64)=db.query_row("SELECT n,total_raids FROM privacy_counts WHERE kind='week' AND mode=1 AND map=2 AND role=1",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    assert_eq!((stage, carry), (0, 0));
    assert_eq!(week, (5, 10));
    archive_projection(&db, day + GRACE + 7, 5).unwrap();
    let counts: (i64, i64) = db
        .query_row(
            "SELECT sum(raids),sum(kills) FROM archive.daily_totals",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (10, 16));
}

#[test]
fn mirrored_chunk_verified_before_purge_and_stale_restore_refused() {
    let mut random = [0u8; 16];
    SystemRandom::new().fill(&mut random).unwrap();
    let name = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let root = std::env::temp_dir().join(format!("tarkov-v3-mirror-{name}"));
    std::fs::create_dir(&root).unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let any = 20818i64;
    let day = any - (any + 3).rem_euclid(7);
    for i in 1..=5u8 {
        submit(
            &mut db,
            cred(i),
            packet(i, 1, day, "customs", Some(1)),
            day,
            &[],
        )
        .unwrap();
    }
    // Stale synthetic snapshot from before the verified archive/purge.
    finalize(&mut db, day + GRACE + 7).unwrap();
    let stale = root.join("stale.db");
    db.execute("VACUUM main INTO ?1", [stale.to_str().unwrap()])
        .unwrap();
    let (first, proof) = prepare_archive_file(&mut db, day + GRACE + 7, 5, &root).unwrap();
    assert_eq!(proof.through, day + 6);
    let interrupted = root.join(format!("pending-{}-{}.db", proof.first, proof.through));
    std::fs::rename(&first, &interrupted).unwrap();
    let (same, again) = prepare_archive_file(&mut db, day + GRACE + 14, 5, &root).unwrap();
    assert_eq!(
        (same, again),
        (first.clone(), proof.clone()),
        "resume reuses prepared range, not a larger cursor"
    );
    let fake = root.join("empty-forged.db");
    std::fs::copy(&first, &fake).unwrap();
    {
        let db = Connection::open(&fake).unwrap();
        db.execute_batch(
            "DELETE FROM daily_totals;DELETE FROM extra_totals;DELETE FROM rank_hist;",
        )
        .unwrap();
    }
    let forged = inspect_archive(&fake).unwrap();
    let fake_copy = root.join("empty-forged-copy.db");
    std::fs::copy(&fake, &fake_copy).unwrap();
    assert_ne!(proof.logical, forged.logical);
    assert_eq!(
        commit_verified_archive(&mut db, &fake, &fake_copy, &forged),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(totals(&db).0, 5);
    let alias = root.join("same-inode.db");
    std::fs::hard_link(&first, &alias).unwrap();
    assert_eq!(
        commit_verified_archive(&mut db, &first, &alias, &proof),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    let copy = root.join("verified-1.db");
    assert_eq!(
        commit_verified_archive(&mut db, &first, &first, &proof),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(totals(&db).0, 5);
    std::fs::copy(&first, &copy).unwrap();
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&copy)
        .unwrap()
        .sync_all()
        .unwrap();
    let bad = root.join("tampered.db");
    std::fs::copy(&first, &bad).unwrap();
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&bad)
        .unwrap()
        .write_all(b"synthetic tamper")
        .unwrap();
    assert_eq!(
        commit_verified_archive(&mut db, &first, &bad, &proof),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(totals(&db).0, 5);
    commit_verified_archive(&mut db, &first, &copy, &proof).unwrap();
    commit_verified_archive(&mut db, &first, &copy, &proof).unwrap();
    assert_eq!(totals(&db).0, 0);
    let residue: i64 = db
        .query_row(
            "SELECT count(*) FROM closed_periods WHERE last_day<=?1",
            [proof.through],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(residue, 0);
    require_authoritative_archive(&db, &proof).unwrap();
    let stale_db =
        Connection::open_with_flags(&stale, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(
        require_authoritative_archive(&stale_db, &proof),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    drop(stale_db);
    let wrong = Connection::open_in_memory().unwrap();
    wrong.execute_batch(STAGE).unwrap();
    assert_eq!(
        require_authoritative_archive(&wrong, &proof),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    // Next chunk is contiguous and does not recreate old rows or duplicate
    // already sealed registrations; prior artifact remains byte-identical.
    for i in 1..=5u8 {
        submit(
            &mut db,
            cred(i),
            packet(i + 10, 1, day + 7, "customs", Some(2)),
            day + GRACE + 7,
            &[],
        )
        .unwrap();
    }
    finalize(&mut db, day + GRACE + 14).unwrap();
    let (second, proof2) = prepare_archive_file(&mut db, day + GRACE + 14, 5, &root).unwrap();
    assert_eq!(proof2.first, proof.through + 1);
    assert_eq!(proof2.through, day + 13);
    let copy2 = root.join("verified-2.db");
    std::fs::copy(&second, &copy2).unwrap();
    commit_verified_archive(&mut db, &second, &copy2, &proof2).unwrap();
    require_authoritative_archive(&db, &proof2).unwrap();
    assert_eq!(
        require_authoritative_archive(&db, &proof),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(
        commit_verified_archive(&mut db, &first, &copy, &proof),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    require_authoritative_archive(&db, &proof2).unwrap();
    require_complete_archive_chain(
        &db,
        &[
            (first.clone(), proof.clone()),
            (second.clone(), proof2.clone()),
        ],
    )
    .unwrap();
    assert_eq!(
        require_complete_archive_chain(&db, &[(second.clone(), proof2.clone())]),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(
        require_complete_archive_chain(&db, &[(first.clone(), proof.clone())]),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(inspect_archive(&first).unwrap(), proof);
    let a =
        Connection::open_with_flags(&first, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let b =
        Connection::open_with_flags(&second, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let counts = |x: &Connection| {
        x.query_row("SELECT sum(raids),sum(kills) FROM daily_totals", [], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })
        .unwrap()
    };
    assert_eq!(counts(&a), (5, 5));
    assert_eq!(counts(&b), (5, 10));
    drop(a);
    drop(b);
    for p in [
        stale, first, copy, bad, second, copy2, fake, fake_copy, alias,
    ] {
        std::fs::remove_file(p).unwrap();
    }
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn missing_corrupt_week_key_and_stored_slot_fail_closed() {
    let day = 20818;
    let make = || {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(STAGE).unwrap();
        submit(
            &mut db,
            cred(1),
            packet(1, 1, day, "customs", Some(1)),
            day,
            &[],
        )
        .unwrap();
        db
    };
    let mut missing = make();
    missing
        .execute("DELETE FROM period_keys WHERE kind='week'", [])
        .unwrap();
    assert_eq!(
        submit(
            &mut missing,
            cred(2),
            packet(2, 1, day, "customs", Some(1)),
            day,
            &[]
        ),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(totals(&missing), (1, 1, 1, 120));
    assert_eq!(
        finalize(&mut missing, day + 70),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    let mut corrupt = make();
    corrupt
        .execute(
            "UPDATE period_keys SET secret=zeroblob(32) WHERE kind='week'",
            [],
        )
        .unwrap();
    assert_eq!(
        submit(
            &mut corrupt,
            cred(2),
            packet(2, 1, day, "customs", Some(1)),
            day,
            &[]
        ),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(
        finalize(&mut corrupt, day + 70),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    let mut wrongslot = make();
    wrongslot
        .execute("UPDATE staged_events SET week_slot=zeroblob(32)", [])
        .unwrap();
    assert_eq!(
        submit(
            &mut wrongslot,
            cred(1),
            packet(1, 2, day, "customs", Some(2)),
            day,
            &[]
        ),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(totals(&wrongslot), (1, 1, 1, 120));
    assert_eq!(
        finalize(&mut wrongslot, day + 70),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    let mut day_corrupt = make();
    day_corrupt
        .execute("UPDATE staged_events SET day_slot=zeroblob(32)", [])
        .unwrap();
    assert_eq!(
        finalize(&mut day_corrupt, day + 70),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    let mut value_corrupt = make();
    value_corrupt
        .execute("UPDATE staged_events SET kills=999", [])
        .unwrap();
    assert_eq!(
        submit(
            &mut value_corrupt,
            cred(1),
            packet(1, 2, day, "customs", Some(2)),
            day,
            &[]
        ),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(
        finalize(&mut value_corrupt, day + 70),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    let mut carry_corrupt = Connection::open_in_memory().unwrap();
    carry_corrupt.execute_batch(STAGE).unwrap();
    let monday = day - (day + 3).rem_euclid(7);
    submit(
        &mut carry_corrupt,
        cred(1),
        packet(1, 1, monday, "customs", Some(1)),
        monday,
        &[],
    )
    .unwrap();
    finalize(&mut carry_corrupt, monday + GRACE + 1).unwrap();
    carry_corrupt
        .execute("UPDATE week_pending SET slot=zeroblob(32)", [])
        .unwrap();
    assert_eq!(
        finalize(&mut carry_corrupt, monday + GRACE + 7),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
}
#[test]
fn seal_query_plans_use_period_slot_indexes_not_large_sort() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    for (sql, expected) in [
        (DAY_SCAN, "staged_owner_day"),
        (WEEK_SCAN, "staged_week_order"),
    ] {
        let mut st = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let details = st
            .query_map([20818], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(details.iter().any(|d| d.contains(expected)), "{details:?}");
        assert!(
            !details.iter().any(|d| d.contains("TEMP B-TREE")),
            "{details:?}"
        );
    }
}

#[test]
fn frozen_v1_codebook_and_malformed_blobs_rejected() {
    assert!(codebook_verified());
    let e = Extra {
        metric: "raid_outcome".into(),
        bucket: "runner".into(),
        observations: 1,
        value: 1,
    };
    let packed = pack_extras(std::slice::from_ref(&e)).unwrap();
    assert_eq!(unpack_extras(&packed).unwrap(), vec![e.clone()]);
    assert!(unpack_extras(&pack_extras(&[e.clone(), e.clone()]).unwrap()).is_none());
    let mut tail = packed.clone();
    tail.push(0);
    assert!(unpack_extras(&tail).is_none());
    assert!(unpack_extras(&[1, 255, 255, 255, 255, 255]).is_none());
    assert!(unpack_extras(&[1, 1, 255, 127, 0, 1, 1]).is_none()); // invalid metric ordinal
    assert!(unpack_extras(&[1, 1, 0, 255, 127, 1, 1]).is_none()); // invalid outcome bucket
    assert!(
        pack_extras(&[Extra {
            observations: 0,
            ..e.clone()
        }])
        .is_err()
    );
    assert!(
        pack_extras(&[Extra {
            metric: "unapproved".into(),
            ..e.clone()
        }])
        .is_err()
    );
}
#[test]
#[ignore = "explicit local synthetic size fixture only; no production storage"]
fn anonymous_v3_external_seal_profile() {
    let root = PathBuf::from(
        std::env::var_os("APP_V3_EXTERNAL_QA_ROOT").expect("synthetic QA root required"),
    );
    assert!(
        root.file_name().unwrap() == "private-v3-loopback"
            && root
                .parent()
                .and_then(|p| p.file_name())
                .unwrap()
                .to_string_lossy()
                .starts_with("size-fixture-")
    );
    let stage = root.join("aggregate-synthetic.db");
    let mut db = local_open(&stage).unwrap();
    let (n, day): (i64, i64) = db
        .query_row("SELECT count(*),max(day) FROM staged_events", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert!((1..=20000).contains(&n));
    let before = std::fs::metadata(&stage).unwrap().len();
    let t = Instant::now();
    finalize(&mut db, day + 100).unwrap();
    let seal_ms = t.elapsed().as_millis();
    let after_seal = std::fs::metadata(&stage).unwrap().len();
    let carried: i64 = db
        .query_row("SELECT count(*) FROM week_pending", [], |r| r.get(0))
        .unwrap();
    let keys: i64 = db
        .query_row("SELECT count(*) FROM period_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!((carried, keys), (0, 0));
    let ar = root.join("aggregate-archive");
    std::fs::create_dir(&ar).unwrap();
    let archive_clock = Instant::now();
    let (source, proof) = prepare_archive_file(&mut db, day + 100, 5, &ar).unwrap();
    let mirror = ar.join("mirror.db");
    std::fs::copy(&source, &mirror).unwrap();
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&mirror)
        .unwrap()
        .sync_all()
        .unwrap();
    commit_verified_archive(&mut db, &source, &mirror, &proof).unwrap();
    let archive_ms = archive_clock.elapsed().as_millis();
    let after = std::fs::metadata(&stage).unwrap().len();
    let reusable_pages: i64 = db
        .pragma_query_value(None, "freelist_count", |r| r.get(0))
        .unwrap();
    println!(
        "PROFILE raids={n} before={before} after_seal={after_seal} after_purge={after} reusable_pages={reusable_pages} archive_bytes={} seal_ms={seal_ms} archive_ms={archive_ms}",
        std::fs::metadata(source).unwrap().len()
    );
}

#[test]
fn missing_closed_week_cannot_be_purged_as_empty_projection() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let day = 20818;
    submit(
        &mut db,
        cred(1),
        packet(1, 1, day, "customs", Some(1)),
        day,
        &[],
    )
    .unwrap();
    finalize(&mut db, day + 80).unwrap();
    db.execute("DELETE FROM closed_periods WHERE kind='week'", [])
        .unwrap();
    assert_eq!(
        archive_projection(&db, day + 80, 5),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(totals(&db).0, 1);
}

#[test]
fn concurrent_matching_receipts_do_not_regress_archive_cursor() {
    let mut random = [0u8; 16];
    SystemRandom::new().fill(&mut random).unwrap();
    let name = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let root = std::env::temp_dir().join(format!("tarkov-v3-concurrent-{name}"));
    std::fs::create_dir(&root).unwrap();
    let stage = root.join("stage.db");
    let mut db = Connection::open(&stage).unwrap();
    db.execute_batch(STAGE).unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let day = 20818;
    for i in 1..=5u8 {
        submit(
            &mut db,
            cred(i),
            packet(i, 1, day, "customs", Some(1)),
            day,
            &[],
        )
        .unwrap();
    }
    finalize(&mut db, day + 70).unwrap();
    let (source, proof) = prepare_archive_file(&mut db, day + 70, 5, &root).unwrap();
    let mirror = root.join("mirror.db");
    std::fs::copy(&source, &mirror).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let (stage, source, mirror, proof, barrier) = (
            stage.clone(),
            source.clone(),
            mirror.clone(),
            proof.clone(),
            barrier.clone(),
        );
        tasks.push(std::thread::spawn(move || {
            let mut db = Connection::open(&stage).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            barrier.wait();
            commit_verified_archive(&mut db, &source, &mirror, &proof)
        }));
    }
    let results = tasks
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect::<Vec<_>>();
    assert!(results.iter().any(|r| r.is_ok()), "{results:?}");
    // A checkpoint can contend with the other connection. Retrying exact
    // proof is safe and idempotent after concurrent transaction completion.
    commit_verified_archive(&mut db, &source, &mirror, &proof).unwrap();
    require_authoritative_archive(&db, &proof).unwrap();
    assert_eq!(totals(&db).0, 0);
    let cursor: i64 = db
        .query_row("SELECT closed_through FROM archive_control", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(cursor, proof.through);
    drop(db);
    for p in [
        source,
        mirror,
        stage,
        root.join("stage.db-wal"),
        root.join("stage.db-shm"),
    ] {
        if p.is_file() {
            std::fs::remove_file(p).unwrap();
        }
    }
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn missing_privacy_evidence_is_corruption_not_suppression() {
    let any = 20818i64;
    let day = any - (any + 3).rem_euclid(7);
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    submit(
        &mut db,
        cred(1),
        packet(1, 1, day, "customs", Some(1)),
        day,
        &[],
    )
    .unwrap();
    finalize(&mut db, day + 80).unwrap();
    db.execute("DELETE FROM privacy_counts", []).unwrap();
    assert_eq!(
        archive_projection(&db, day + 80, 5),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    for i in 1..=5u8 {
        submit(
            &mut db,
            cred(i),
            packet(i, 1, day, "customs", Some(1)),
            day,
            &[],
        )
        .unwrap();
    }
    finalize(&mut db, day + 80).unwrap();
    db.execute("DELETE FROM extra_privacy WHERE metric='raid_outcome'", [])
        .unwrap();
    assert_eq!(
        archive_projection(&db, day + 80, 5),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
}

pub(crate) fn router(config: crate::config::Config) -> Router {
    let intake = super::gate::enabled();
    let privacy = super::gate::privacy_enabled();
    if !intake && !privacy {
        return Router::new();
    }
    let Ok(store) = super::gate::PilotStore::configured() else {
        return Router::new();
    };
    let bind = std::env::var("RUST_API_BIND").unwrap_or_else(|_| "127.0.0.1:3001".into());
    if !bind
        .parse::<std::net::SocketAddr>()
        .is_ok_and(|a| a.ip().is_loopback())
    {
        return Router::new();
    }
    let Some(proxy_key) = std::env::var("APP_V3_PROXY_KEY")
        .ok()
        .and_then(|v| hex::<32>(&v))
    else {
        return Router::new();
    };
    let (intake, quota) = match QuotaPolicy::configured() {
        Ok(quota) => (intake, quota),
        // Bad intake configuration must not quietly raise limits or
        // close the independently authorized private contact route.
        Err(_) => (false, QuotaPolicy::maximum()),
    };
    if !intake && !privacy {
        return Router::new();
    }
    let trusted = Arc::new("x-real-ip".to_owned());
    let cycles = config
        .public_seasons(crate::now_ms())
        .into_iter()
        .filter_map(|s| {
            let end = s.ends_at?;
            let first = s.starts_at.saturating_add(DAY - 1).div_euclid(DAY);
            let last = end.div_euclid(DAY) - 1; // only fully covered UTC days
            (first <= last && crate::config::canonical_cycle(&s.cycle_id).is_some()).then_some(
                CycleSpec {
                    id: s.cycle_id,
                    first,
                    last,
                },
            )
        })
        .collect();
    local_routes(
        LocalHttp {
            registry: store.registry(),
            aggregate: store.stage(),
            gate: Arc::new(Semaphore::new(1)),
            cycles: Arc::new(cycles),
            store: Some(Arc::new(store)),
            trusted,
            proxy_key: Some(proxy_key),
            quota,
        },
        intake,
        privacy,
    )
}
pub(crate) fn run_init(root: &Path) -> R<()> {
    let (registry, stage) = super::gate::create_store(root)?;
    let st = Connection::open(&stage).map_err(unavailable)?;
    st.pragma_update(None, "auto_vacuum", "INCREMENTAL")
        .map_err(unavailable)?;
    st.execute_batch(STAGE).map_err(unavailable)?;
    st.pragma_update(None, "application_id", super::gate::STAGE_ID)
        .map_err(unavailable)?;
    st.pragma_update(None, "journal_mode", "WAL")
        .map_err(unavailable)?;
    st.pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let today = crate::now_ms().div_euclid(DAY);
    st.execute(
        "UPDATE continuity SET maintenance_day=?1 WHERE id=1",
        [today],
    )
    .map_err(unavailable)?;
    st.execute(
        "UPDATE sealed_watermark SET day=?1 WHERE id=1",
        [today - GRACE - 1],
    )
    .map_err(unavailable)?;
    let store: [u8; 16] = st
        .query_row("SELECT store_id FROM archive_control WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(unavailable)?;
    let r = Connection::open(&registry).map_err(unavailable)?;
    r.pragma_update(None, "auto_vacuum", "INCREMENTAL")
        .map_err(unavailable)?;
    r.execute_batch(ACTIVITY).map_err(unavailable)?;
    r.execute(
        "INSERT INTO registry_control(id,store_id) VALUES(1,?1)",
        [store.as_slice()],
    )
    .map_err(unavailable)?;
    r.pragma_update(None, "application_id", super::gate::REGISTRY_ID)
        .map_err(unavailable)?;
    r.pragma_update(None, "journal_mode", "WAL")
        .map_err(unavailable)?;
    r.pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    Ok(())
}

#[test]
fn unbound_pending_is_reserialized_and_trailing_or_hidden_schema_refused() {
    let mut random = [0u8; 16];
    SystemRandom::new().fill(&mut random).unwrap();
    let name = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let root = std::env::temp_dir().join(format!("v3-unbound-{name}"));
    std::fs::create_dir(&root).unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let d = 20818;
    for i in 1..=5u8 {
        submit(
            &mut db,
            cred(i),
            packet(i, 1, d, "customs", Some(1)),
            d,
            &[],
        )
        .unwrap();
    }
    finalize(&mut db, d + 80).unwrap();
    let (path, proof) = prepare_archive_file(&mut db, d + 80, 5, &root).unwrap();
    db.execute("UPDATE archive_prepared SET file_digest=NULL", [])
        .unwrap();
    {
        let a = Connection::open(&path).unwrap();
        a.execute_batch("CREATE VIEW hidden_marker AS SELECT 'synthetic-only';")
            .unwrap();
    }
    assert!(inspect_archive(&path).is_err());
    let rebuilt = prepare_archive_file(&mut db, d + 80, 5, &root).unwrap();
    assert_eq!(rebuilt.1.logical, proof.logical);
    assert!(inspect_archive(&rebuilt.0).is_ok());
    let trailer = root.join("trailer.db");
    std::fs::copy(&rebuilt.0, &trailer).unwrap();
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&trailer)
        .unwrap()
        .write_all(b"synthetic-only")
        .unwrap();
    assert!(inspect_archive(&trailer).is_err());
    for e in std::fs::read_dir(&root).unwrap() {
        let e = e.unwrap();
        assert!(e.file_type().unwrap().is_file());
        std::fs::remove_file(e.path()).unwrap();
    }
    std::fs::remove_dir(root).unwrap();
}
#[tokio::test]
async fn guarded_receiver_requires_signed_receipt_lock_quota_and_monotonic_serial() {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut random = [0u8; 16];
    SystemRandom::new().fill(&mut random).unwrap();
    let name = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let root = std::env::temp_dir().join(format!("v3-guarded-{name}"));
    run_init(&root).unwrap();
    let key = Ed25519KeyPair::from_seed_unchecked(&[23; 32]).unwrap();
    let hx = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    std::fs::write(root.join("ledger.pub"), hx(key.public_key().as_ref())).unwrap();
    let store = super::gate::PilotStore::open_for_test(&root).unwrap();
    let state = LocalHttp {
        registry: store.registry(),
        aggregate: store.stage(),
        gate: Arc::new(Semaphore::new(1)),
        cycles: Arc::new(vec![]),
        store: Some(Arc::new(store.clone())),
        trusted: Arc::new("x-real-ip".into()),
        proxy_key: Some([0xab; 32]),
        quota: QuotaPolicy::maximum(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, done) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(listener, local_router(state))
            .with_graceful_shutdown(async {
                let _ = done.await;
            })
            .await
            .unwrap();
    });
    async fn call(addr: std::net::SocketAddr, path: &str, data: serde_json::Value, status: u16) {
        let token = format!("{}.{}", "91".repeat(16), "92".repeat(32));
        let body = serde_json::to_string(&data).unwrap();
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        sock.write_all(format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nX-App-V3-Proxy: {}\r\nX-Real-IP: 192.0.2.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}","ab".repeat(32),body.len()).as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(10), sock.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "{path}: {response}"
        );
        if status == 204 {
            assert_eq!(response.split("\r\n\r\n").nth(1), Some(""));
        }
    }
    let receipt = |nonce: u8| {
        let db = local_open(&store.stage()).unwrap();
        let lineage: [u8; 16] = db
            .query_row("SELECT store_id FROM archive_control", [], |r| r.get(0))
            .unwrap();
        drop(db);
        let now = crate::now_ms();
        let r = super::gate::Receipt {
            version: 2,
            store_id: hx(&lineage),
            serial: 1,
            previous_receipt_sha256: None,
            verified_ms: now - 1,
            manifest_sha256: hx(&[nonce; 32]),
            archive_cursor: -1,
            archive_chain: vec![],
        };
        let payload = serde_json::to_string(&r).unwrap();
        let signature = hx(key
            .sign(&super::gate::receipt_signing_bytes(&payload))
            .as_ref());
        let raw = serde_json::to_vec(&super::gate::Envelope { payload, signature }).unwrap();
        let state = super::gate::AnchorState {
            version: 2,
            public_key: hx(key.public_key().as_ref()),
            anchor_id: "ad".repeat(16),
            receipt: Some(String::from_utf8(raw.clone()).unwrap()),
        };
        let payload = serde_json::to_string(&state).unwrap();
        let signature = hx(key.sign(&super::gate::anchor_message(&payload)).as_ref());
        (
            raw,
            serde_json::to_vec(&super::gate::Envelope { payload, signature }).unwrap(),
        )
    };
    call(addr, "/api/app/v3/register", json!({"version":3}), 503).await;
    for spoof in [
        "",
        "X-App-V3-Proxy: not-authorized\r\n",
        "X-App-V3-Proxy: ab\r\nX-Real-IP: 192.0.2.1\r\n",
    ] {
        let token = format!("{}.{}", "91".repeat(16), "92".repeat(32));
        let body = r#"{"version":3}"#;
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        sock.write_all(format!("POST /api/app/v3/register HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n{spoof}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(10), sock.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 403 "), "{response}");
    }
    let (raw_valid, valid) = receipt(1);
    std::fs::write(root.join("receipt.json"), &raw_valid).unwrap();
    call(addr, "/api/app/v3/register", json!({"version":3}), 503).await;
    // A genuine signature but wrong independent anchor ID is refused too.
    let bad_anchor = super::gate::AnchorState {
        version: 2,
        public_key: hx(key.public_key().as_ref()),
        anchor_id: "bc".repeat(16),
        receipt: Some(String::from_utf8(raw_valid.clone()).unwrap()),
    };
    let payload = serde_json::to_string(&bad_anchor).unwrap();
    let signature = hx(key.sign(&super::gate::anchor_message(&payload)).as_ref());
    let bad = serde_json::to_vec(&super::gate::Envelope { payload, signature }).unwrap();
    std::fs::write(root.join("receipt.json"), bad).unwrap();
    call(addr, "/api/app/v3/register", json!({"version":3}), 503).await;
    let stage = local_open(&store.stage()).unwrap();
    assert_eq!(
        stage
            .pragma_query_value(None, "temp_store", |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    drop(stage);
    std::fs::write(root.join("receipt.json"), &valid).unwrap();
    call(addr, "/api/app/v3/register", json!({"version":3}), 204).await;
    let body = serde_json::to_value(packet(
        1,
        1,
        crate::now_ms().div_euclid(DAY),
        "customs",
        Some(0),
    ))
    .unwrap();
    call(addr, "/api/app/v3/raids", body.clone(), 204).await;
    call(addr, "/api/app/v3/raids", body.clone(), 204).await;
    call(addr, "/api/app/v2/raids", body.clone(), 404).await;
    call(addr, "/api/app/v3/stats", json!({}), 404).await;
    call(addr, "/api/app/v3/raids?secret=x", body, 400).await;
    let (_, different) = receipt(2);
    std::fs::write(root.join("receipt.json"), different).unwrap();
    call(addr, "/api/app/v3/activity", json!({"version":3}), 503).await;
    std::fs::write(root.join("receipt.json"), &valid).unwrap();
    let held = store.acquire().unwrap();
    call(addr, "/api/app/v3/activity", json!({"version":3}), 503).await;
    drop(held);
    call(addr, "/api/app/v3/activity", json!({"version":3}), 204).await;
    // A conflicting same-serial signature stays rejected after legitimate retry.
    let (_, conflict) = receipt(3);
    std::fs::write(root.join("receipt.json"), conflict).unwrap();
    call(addr, "/api/app/v3/activity", json!({"version":3}), 503).await;
    std::fs::write(root.join("receipt.json"), valid).unwrap();
    let full = root.join("synthetic-full");
    std::fs::File::create(&full)
        .unwrap()
        .set_len(32 * 1024 * 1024)
        .unwrap();
    call(addr, "/api/app/v3/activity", json!({"version":3}), 503).await;
    std::fs::remove_file(full).unwrap();
    call(addr, "/api/app/v3/activity", json!({"version":3}), 204).await;
    // Aggregate authority no longer signs raw continuity counters. Invalid
    // local counters and stale maintenance must still refuse ordinary ingress;
    // sanctioned recovery is tested separately and never reads older raw DBs.
    {
        let db = local_open(&store.stage()).unwrap();
        let seq: i64 = db
            .query_row("SELECT seq FROM continuity", [], |r| r.get(0))
            .unwrap();
        db.execute("UPDATE continuity SET seq=-1", []).unwrap();
        drop(db);
        call(addr, "/api/app/v3/activity", json!({"version":3}), 503).await;
        let db = local_open(&store.stage()).unwrap();
        db.execute("UPDATE continuity SET seq=?1,maintenance_day=-1", [seq])
            .unwrap();
        drop(db);
        call(addr, "/api/app/v3/activity", json!({"version":3}), 503).await;
        let db = local_open(&store.stage()).unwrap();
        db.execute(
            "UPDATE continuity SET maintenance_day=?1",
            [crate::now_ms().div_euclid(DAY)],
        )
        .unwrap();
    }
    stop.send(()).unwrap();
    server.await.unwrap();
    let db = local_open(&store.stage()).unwrap();
    assert_eq!(totals(&db), (1, 0, 1, 120));
    drop(db);
    for e in std::fs::read_dir(&root).unwrap() {
        let e = e.unwrap();
        assert!(e.file_type().unwrap().is_file());
        std::fs::remove_file(e.path()).unwrap();
    }
    std::fs::remove_dir(root).unwrap();
}

/// Authorized recovery from the latest *projected aggregate-only* archive.
/// Both databases must be newly initialized and empty: never restore an old raw
/// stage/registry or attempt to reconstruct a previously linked contributor.
/// All logical raid dates through the recovery UTC day are closed forever.
fn recover_aggregate_state(
    stage: &mut Connection,
    registry: &mut Connection,
    verified: &super::gate::Verified,
    now: i64,
) -> R<()> {
    let today = now.div_euclid(DAY);
    if stage
        .pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))
        .map_err(unavailable)?
        != super::gate::STAGE_ID
        || registry
            .pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))
            .map_err(unavailable)?
            != super::gate::REGISTRY_ID
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let sr:([u8;16],bool)=stage.query_row("SELECT store_id,closed_through=-1 AND last_digest IS NULL AND last_first IS NULL FROM archive_control WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(unavailable)?;
    let rr: ([u8; 16], i64) = registry
        .query_row(
            "SELECT store_id,seq FROM registry_control WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(unavailable)?;
    let busy:bool=stage.query_row("SELECT EXISTS(SELECT 1 FROM staged_events) OR EXISTS(SELECT 1 FROM week_pending) OR EXISTS(SELECT 1 FROM period_keys) OR EXISTS(SELECT 1 FROM daily_totals) OR EXISTS(SELECT 1 FROM daily_extra) OR EXISTS(SELECT 1 FROM closed_periods) OR EXISTS(SELECT 1 FROM receipt_totals) OR EXISTS(SELECT 1 FROM receipt_quota) OR EXISTS(SELECT 1 FROM privacy_counts) OR EXISTS(SELECT 1 FROM extra_privacy) OR EXISTS(SELECT 1 FROM rank_hist) OR EXISTS(SELECT 1 FROM cycle_bounds) OR EXISTS(SELECT 1 FROM archive_prepared) OR EXISTS(SELECT 1 FROM erase_control)",[],|r|r.get(0)).map_err(unavailable)?;
    let clean_stage:bool=stage.query_row("SELECT (SELECT serial=0 AND digest IS NULL AND verified=-1 AND archive_cursor=-1 FROM ledger_control WHERE id=1) AND (SELECT seq=0 AND maintenance_day BETWEEN -1 AND ?1 FROM continuity WHERE id=1) AND (SELECT fault=0 FROM retention_fault WHERE id=1) AND (SELECT day=CASE WHEN (SELECT maintenance_day FROM continuity WHERE id=1)=-1 THEN -1 ELSE (SELECT maintenance_day FROM continuity WHERE id=1)-?2-1 END FROM sealed_watermark WHERE id=1) AND (SELECT day_floor=-1 AND blocked_through=-1 FROM receipt_guard WHERE id=1)",params![today,GRACE],|r|r.get(0)).map_err(unavailable)?;
    let rg_busy:bool=registry.query_row("SELECT EXISTS(SELECT 1 FROM registrations) OR EXISTS(SELECT 1 FROM activity_daily) OR EXISTS(SELECT 1 FROM privacy_cases) OR EXISTS(SELECT 1 FROM erased_credentials) OR EXISTS(SELECT 1 FROM erase_control) OR EXISTS(SELECT 1 FROM erase_results) OR (SELECT registrations_count<>0 OR blocked_through<>-1 FROM registration_guard WHERE id=1) OR (SELECT invalid_through_ms<>-1 FROM privacy_guard WHERE id=1)",[],|r|r.get(0)).map_err(unavailable)?;
    if busy
        || rg_busy
        || !clean_stage
        || !sr.1
        || sr.0 != rr.0
        || rr.1 != 0
        || verified.receipt.archive_cursor > today - GRACE - 1
        || verified.receipt.verified_ms > now
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let tx = stage
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let first = verified.receipt.archive_chain.last().map(|x| x.first);
    if tx.execute("UPDATE archive_control SET store_id=?1,closed_through=?2,last_digest=?3,last_first=?4 WHERE id=1 AND closed_through=-1",params![verified.store.as_slice(),verified.receipt.archive_cursor,verified.last_archive_digest.as_ref().map(|x|x.as_slice()),first]).map_err(unavailable)?!=1
       ||tx.execute("UPDATE ledger_control SET serial=?1,digest=?2,verified=?3,archive_cursor=?4 WHERE id=1 AND serial=0",params![verified.receipt.serial,verified.digest.as_slice(),verified.receipt.verified_ms,verified.receipt.archive_cursor]).map_err(unavailable)?!=1
       ||tx.execute("UPDATE sealed_watermark SET day=?1 WHERE id=1",[today]).map_err(unavailable)?!=1
       ||tx.execute("UPDATE continuity SET seq=seq+1,maintenance_day=?1 WHERE id=1",[today]).map_err(unavailable)?!=1 {
          return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    tx.commit().map_err(unavailable)?;
    let tx = registry
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    if tx
        .execute(
            "UPDATE registry_control SET store_id=?1,seq=seq+1 WHERE id=1",
            [verified.store.as_slice()],
        )
        .map_err(unavailable)?
        != 1
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    tx.commit().map_err(unavailable)?;
    restrict_recovered_pilot(stage, registry, now)?;
    checkpoint_secure(stage)?;
    checkpoint_secure(registry)
}
#[test]
fn aggregate_only_recovery_closes_old_logical_dates_and_never_adopts_raw_state() {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let key = Ed25519KeyPair::from_seed_unchecked(&[81; 32]).unwrap();
    let public = key.public_key().as_ref().try_into().unwrap();
    let now = crate::now_ms();
    let today = now.div_euclid(DAY);
    let r = super::gate::Receipt {
        version: 2,
        store_id: "12".repeat(16),
        serial: 1,
        previous_receipt_sha256: None,
        verified_ms: now - 1,
        manifest_sha256: "ab".repeat(32),
        archive_cursor: -1,
        archive_chain: vec![],
    };
    let payload = serde_json::to_string(&r).unwrap();
    let signature = hex_string(
        key.sign(&super::gate::receipt_signing_bytes(&payload))
            .as_ref(),
    );
    let bytes = serde_json::to_vec(&super::gate::Envelope { payload, signature }).unwrap();
    let verified = super::gate::verify_envelope(&bytes, public, now).unwrap();
    let mut stage = Connection::open_in_memory().unwrap();
    stage.execute_batch(STAGE).unwrap();
    let mut registry = Connection::open_in_memory().unwrap();
    registry.execute_batch(ACTIVITY).unwrap();
    let fresh: Vec<u8> = stage
        .query_row("SELECT store_id FROM archive_control", [], |r| r.get(0))
        .unwrap();
    registry
        .execute("INSERT INTO registry_control VALUES(1,?1,0)", [fresh])
        .unwrap();
    stage
        .pragma_update(None, "application_id", super::gate::STAGE_ID)
        .unwrap();
    registry
        .pragma_update(None, "application_id", super::gate::REGISTRY_ID)
        .unwrap();
    stage
        .execute("UPDATE retention_fault SET fault=1", [])
        .unwrap();
    assert!(recover_aggregate_state(&mut stage, &mut registry, &verified, now).is_err());
    stage
        .execute("UPDATE retention_fault SET fault=0", [])
        .unwrap();
    stage
        .execute("INSERT INTO cycle_bounds VALUES('synthetic',1,2)", [])
        .unwrap();
    assert!(recover_aggregate_state(&mut stage, &mut registry, &verified, now).is_err());
    stage.execute("DELETE FROM cycle_bounds", []).unwrap();
    recover_aggregate_state(&mut stage, &mut registry, &verified, now).unwrap();
    assert_eq!(
        registry
            .query_row("SELECT count(*) FROM registrations", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        stage
            .query_row("SELECT day FROM sealed_watermark", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        today
    );
    assert_eq!(
        activity(&mut registry, cred(1), today, true, false),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    activity(&mut registry, cred(1), today + 1, true, false).unwrap();
    assert_eq!(
        submit(
            &mut stage,
            cred(1),
            packet(1, 1, today, "customs", Some(1)),
            today + 1,
            &[]
        ),
        Err(StatusCode::GONE)
    );
    let mut mixed = packet(2, 1, today + 1, "customs", Some(1));
    mixed
        .raids
        .extend(packet(3, 1, today, "customs", Some(3)).raids);
    assert_eq!(
        submit(&mut stage, cred(1), mixed, today + 1, &[]),
        Err(StatusCode::GONE)
    );
    assert_eq!(totals(&stage).0, 0);
    submit(
        &mut stage,
        cred(1),
        packet(2, 1, today + 1, "customs", Some(1)),
        today + 1,
        &[],
    )
    .unwrap();
    assert_eq!(totals(&stage).0, 1);
    assert!(recover_aggregate_state(&mut stage, &mut registry, &verified, now + DAY).is_err());
    assert_eq!(totals(&stage).0, 1);
}
pub(super) fn restrict_recovered_pilot(
    stage: &mut Connection,
    registry: &Connection,
    now_ms: i64,
) -> R<()> {
    let today = now_ms.div_euclid(DAY);
    let (total, blocked_registration) = pilot_registry_state(registry)?;
    let (floor, blocked) = receipt_guard_state(stage)?;
    if today < floor
        || today < blocked
        || today < blocked_registration
        || today < last_activity_day(registry)?
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // A permanent aggregate recovery does not preserve temporary intake writes.
    // Do not reopen today's enrollment/mutation budget after total loss.
    let tx = stage
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    tx.execute(
        "UPDATE receipt_guard SET day_floor=?1,blocked_through=?1 WHERE id=1",
        [today],
    )
    .map_err(unavailable)?;
    tx.execute("UPDATE continuity SET seq=seq+1 WHERE id=1", [])
        .map_err(unavailable)?;
    tx.commit().map_err(unavailable)?;
    let tx = registry.unchecked_transaction().map_err(unavailable)?;
    if tx
        .execute(
            "UPDATE registration_guard SET blocked_through=?1 WHERE id=1 AND registrations_count=?2 AND blocked_through<=?1",
            params![today,total],
        )
        .map_err(unavailable)?
        != 1
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // A fresh raw store cannot reopen an earlier privacy challenge. Preserve
    // the conservative time floor and require an explicitly fresh case.
    rights::privacy_floor(&tx)?;
    // Same-day clock rollback must not allow a proof from a later timestamp
    // in the restored image to become valid again when the clock catches up.
    let last_issued: i64 = tx
        .query_row(
            "SELECT coalesce(max(created_ms),-1) FROM privacy_cases",
            [],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    tx.execute(
        "UPDATE privacy_guard SET invalid_through_ms=max(invalid_through_ms,?1,?2) WHERE id=1",
        params![now_ms, last_issued],
    )
    .map_err(unavailable)?;
    tx.execute("UPDATE registry_control SET seq=seq+1 WHERE id=1", [])
        .map_err(unavailable)?;
    tx.commit().map_err(unavailable)
}
pub(crate) fn run_status(root: &Path) -> R<()> {
    let store = super::gate::PilotStore::open(root)?;
    let _lease = store.acquire()?;
    let u = store.usage()?;
    let registry = local_open(&store.registry())?;
    let stage = local_open(&store.stage())?;
    let (lineage, cursor, last, sealed) = store.identity(&registry, &stage)?;
    let authority_ready = store.historical_receipt(crate::now_ms()).is_ok_and(|r| {
        r.is_some_and(|v| {
            v.store == lineage
                && v.receipt.archive_cursor == cursor
                && v.last_archive_digest.as_ref().map(|x| x.as_slice()) == last.as_deref()
        })
    });
    let staged: i64 = stage
        .query_row("SELECT count(*) FROM staged_events", [], |r| r.get(0))
        .map_err(unavailable)?;
    let carry: i64 = stage
        .query_row("SELECT count(*) FROM week_pending", [], |r| r.get(0))
        .map_err(unavailable)?;
    let (total_registrations, registration_blocked_through) = pilot_registry_state(&registry)?;
    let (day_floor, blocked_through) = receipt_guard_state(&stage)?;
    let today = crate::now_ms().div_euclid(DAY);
    let (new_raids, corrections): (i64, i64) = stage
        .query_row(
            "SELECT new_raids,corrections FROM receipt_totals WHERE day=?1",
            [today],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(unavailable)?
        .unwrap_or((0, 0));
    let registrations_today: i64 = registry
        .query_row(
            "SELECT coalesce((SELECT new_registrations FROM activity_daily WHERE day=?1),0)",
            [today],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    let quota = QuotaPolicy::configured()?;
    let erase_pending = erase::state(&stage)?.is_some() || erase::state(&registry)?.is_some();
    println!(
        "{}",
        json!({"aggregate_authority_ready":authority_ready,"erase_pending":erase_pending,"bytes":u.bytes,"used_bytes":u.used,"available_bytes":u.available,"warning":u.warning,"registration_stop":!authority_ready||erase_pending||u.registration_stopped||today<=registration_blocked_through||today<last_activity_day(&registry)?||registrations_today>=quota.registrations,"receipt_stop":!authority_ready||erase_pending||u.receipt_stopped||today<day_floor,"mutation_blocked_through_day":blocked_through,"registration_blocked_through_day":registration_blocked_through,"total_registrations":total_registrations,"registrations_today":registrations_today,"new_raids_today":new_raids,"corrections_today":corrections,"registration_daily_limit":quota.registrations,"new_raid_daily_limit":quota.new_raids,"correction_daily_limit":quota.corrections,"archive_cursor":cursor,"sealed_through":sealed,"staged":staged,"weekly_pending":carry})
    );
    Ok(())
}
fn private_new_dir(path: &Path) -> R<()> {
    if !path.is_absolute() || path.exists() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(unavailable)?;
    super::gate::private_root(path).map(|_| ())
}
fn archive_dir(store: &super::gate::PilotStore) -> R<PathBuf> {
    let d = store.root().join("archives");
    if !d.exists() {
        private_new_dir(&d)?;
    }
    super::gate::private_root(&d)
}
fn hex_string(bytes: &[u8]) -> String {
    bytes.iter().map(|x| format!("{x:02x}")).collect()
}
fn proof_from_signed_pending(
    store: &super::gate::PilotStore,
    stage: &Connection,
    verified: &super::gate::Verified,
) -> R<ArchiveProof> {
    let Some((lineage, first, through, k, logical, Some(digest))) = pending_archive(stage)? else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    let signed = verified
        .receipt
        .archive_chain
        .last()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if verified.store != lineage
        || signed.first != first
        || signed.through != through
        || hex::<32>(&signed.logical_sha256) != Some(logical)
        || hex::<32>(&signed.sha256).as_ref().map(|x| x.as_slice()) != Some(digest.as_slice())
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let source = archive_dir(store)?.join(format!("sealed-{first}-{through}.db"));
    let proof = inspect_archive(&source)?;
    if (
        proof.store,
        proof.first,
        proof.through,
        proof.k,
        proof.logical,
    ) != (lineage, first, through, k, logical)
        || proof.digest.as_slice() != digest
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(proof)
}
fn reconcile_receipt(
    store: &super::gate::PilotStore,
    registry: &Connection,
    stage: &mut Connection,
    now: i64,
) -> R<Option<super::gate::Verified>> {
    let (lineage, cursor, last, sealed) = store.identity(registry, stage)?;
    let Some(verified) = store.historical_receipt(now)? else {
        let serial: i64 = stage
            .query_row("SELECT serial FROM ledger_control", [], |r| r.get(0))
            .map_err(unavailable)?;
        if serial != 0 || cursor != -1 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        return Ok(None);
    };
    // Reconcile an independently signed immutable aggregate even if a later
    // raw-expiry fault closed admission. Keep the fault sticky, and require
    // the same exact bound pending proof below for a new cursor.
    store.continuity_for_archive_ack(registry, stage)?;
    if lineage != verified.store || verified.receipt.archive_cursor > sealed {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if verified.receipt.archive_cursor == cursor {
        if verified.last_archive_digest.as_ref().map(|x| x.as_slice()) != last.as_deref() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        super::gate::record_receipt(stage, &verified)?;
    } else if verified.receipt.archive_cursor > cursor {
        let chunk = verified
            .receipt
            .archive_chain
            .last()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if chunk.first != cursor + 1 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let prev = verified.receipt.archive_chain.iter().rev().nth(1);
        if cursor >= 0 && prev.map(|x| x.through) != Some(cursor)
            || prev
                .and_then(|x| hex::<32>(&x.sha256))
                .as_ref()
                .map(|x| x.as_slice())
                != last.as_deref()
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let proof = proof_from_signed_pending(store, stage, &verified)?;
        commit_prepared(stage, &proof, Some(&verified))?;
    } else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(Some(verified))
}
fn expire_unbound_quarantine(root: &Path, now: i64) -> R<()> {
    let dir = root.join("archives");
    if !dir.exists() {
        return Ok(());
    }
    let dir = super::gate::private_root(&dir)?;
    if dir.parent() != Some(root) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut bad = false;
    for item in std::fs::read_dir(dir).map_err(unavailable)? {
        let item = item.map_err(unavailable)?;
        let name = item.file_name();
        let Some(stem) = name
            .to_str()
            .and_then(|n| n.strip_prefix("unbound-"))
            .and_then(|n| n.strip_suffix(".db"))
        else {
            continue;
        };
        let Some((prefix, nonce)) = stem.rsplit_once('-') else {
            bad = true;
            continue;
        };
        if hex::<16>(nonce).is_none() {
            bad = true;
            continue;
        }
        // Timestamp is embedded when the private unbound copy is created;
        // mtime cannot extend its deadline. Legacy exact names without
        // timestamp have no expiry proof and are discarded immediately.
        let started = match prefix.rsplit_once('-') {
            Some((through, at)) if through.parse::<i64>().is_ok() => at.parse::<i64>().ok(),
            None if prefix.parse::<i64>().is_ok() => None,
            _ => {
                bad = true;
                continue;
            }
        };
        let result = (|| -> R<()> {
            super::gate::regular(&item.path())?;
            if started
                .is_none_or(|t| t <= 0 || t > now || now.saturating_sub(t) > 48 * 60 * 60 * 1000)
            {
                std::fs::remove_file(item.path()).map_err(unavailable)?;
            }
            Ok(())
        })();
        if result.is_err() {
            bad = true;
        }
    }
    if bad {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    } else {
        Ok(())
    }
}
fn retention_on_root(root: &Path, now: i64) -> R<()> {
    // The operator's dedicated private root only; no generic database cleanup.
    // This path does not trust a stale receipt, reserve or proxy configuration.
    let root = super::gate::private_root(root)?;
    if root.join("PENDING.json").exists() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let lock = root.join("writer.lock");
    super::gate::regular(&lock)?;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock)
        .map_err(unavailable)?;
    f.try_lock().map_err(unavailable)?;
    let source_gc = operator::gc_exports(&root, now);
    let quarantine_gc = expire_unbound_quarantine(&root, now);
    let open_checked = |name: &str, app: i64| -> R<Connection> {
        let p = root.join(name);
        super::gate::regular(&p)?;
        let db = local_open(&p)?;
        if db
            .pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))
            .map_err(unavailable)?
            != app
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(db)
    };
    let today = now.div_euclid(DAY);
    // Each DB is attempted independently, even if the other is corrupted.
    let rg = open_checked("activity.db", super::gate::REGISTRY_ID)
        .and_then(|db| expire_inactive(&db, today).map(|_| ()));
    let st = open_checked("stage.db", super::gate::STAGE_ID).and_then(|mut db| {
        let raw = retention_stage(&mut db, today);
        let candidates = expire_stuck_candidates(&mut db, today);
        raw?;
        candidates
    });
    source_gc?;
    quarantine_gc?;
    rg?;
    st
}
pub(crate) fn run_retention_only(root: &Path) -> R<()> {
    retention_on_root(root, crate::now_ms())
}
pub(crate) fn run_maintenance(root: &Path) -> R<()> {
    let now = crate::now_ms();
    // Privacy pass precedes and is independent of every admission/authority
    // check. Any fault still stops subsequent archival publication.
    retention_on_root(root, now)?;
    let store = super::gate::PilotStore::open(root)?;
    let _lease = store.acquire()?;
    let _ = store.maintenance_precheck()?;
    let mut stage = local_open(&store.stage())?;
    let registry = local_open(&store.registry())?;
    let today = now.div_euclid(DAY);
    require_retention_safe(&stage)?;
    erase::require_idle(&stage, &registry)?;
    // Bootstrap the permanent archive authority first. Retention already ran.
    if reconcile_receipt(&store, &registry, &mut stage, now)?.is_none() {
        return Ok(());
    }
    let effective = today;
    let (_, cursor, _, sealed) = store.identity(&registry, &stage)?;
    let through = sealed - (sealed + 4).rem_euclid(7);
    let candidate: bool = stage
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM daily_totals WHERE day BETWEEN ?1 AND ?2)",
            params![cursor + 1, through],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    let mut prepared = false;
    if pending_archive(&stage)?.is_some() || through > cursor && candidate {
        let dir = archive_dir(&store)?;
        let _ = prepare_archive_file(&mut stage, effective, 5, &dir)?;
        prepared = true;
    }
    // Reclaim bounded free pages after previously verified purge; no
    // full VACUUM and no unbounded scratch allocation on the site disk.
    for db in [&stage, &registry] {
        db.execute_batch("PRAGMA incremental_vacuum(1024)")
            .map_err(unavailable)?;
        checkpoint_secure(db)?;
    }
    store.postcheck()?;
    println!(
        "{}",
        json!({"sealed_through":sealed,"archive_prepared":prepared,"archive_cursor":cursor})
    );
    Ok(())
}

#[test]
fn reverse_missing_candidate_rows_refuse_archive_and_purge() {
    let day = 20818;
    let make = || {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(STAGE).unwrap();
        for i in 1..=6u8 {
            let mut p = packet(i, 1, day, "customs", Some(1));
            p.raids[0].outcome = Some(if i == 6 { "killed" } else { "survived" }.into());
            submit(&mut db, cred(i), p, day, &[]).unwrap();
        }
        finalize(&mut db, day + 80).unwrap();
        db
    };
    let missing = make();
    missing
        .execute(
            "DELETE FROM daily_extra WHERE metric='raid_outcome' AND bucket='killed'",
            [],
        )
        .unwrap();
    assert_eq!(
        archive_projection(&missing, day + 80, 5),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    let lost = make();
    lost.execute("DELETE FROM daily_totals", []).unwrap();
    assert_eq!(
        archive_projection(&lost, day + 80, 5),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    let both = make();
    both.execute(
        "DELETE FROM daily_extra WHERE metric='raid_outcome' AND bucket='killed'",
        [],
    )
    .unwrap();
    both.execute(
        "DELETE FROM extra_privacy WHERE metric='raid_outcome' AND bucket='killed'",
        [],
    )
    .unwrap();
    assert_eq!(
        archive_projection(&both, day + 80, 5),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
}

#[test]
fn actual_v3_client_shape_rejects_retired_fields_and_bounds_work() {
    let day = 20818;
    let mut v = serde_json::to_value(packet(1, 1, day, "customs", Some(1))).unwrap();
    v["raids"][0]["reconnects"] = json!(1);
    assert!(serde_json::from_value::<Packet>(v).is_err());
    let mut v = serde_json::to_value(packet(1, 1, day, "customs", Some(1))).unwrap();
    v["raids"][0]["stats"]["health_centi"] = json!(1);
    assert!(serde_json::from_value::<Packet>(v).is_err());
    let mut v = serde_json::to_value(packet(1, 1, day, "customs", Some(1))).unwrap();
    v["raids"][0]["stats"]["details"] = json!([{"index":1,"elapsed":1}]);
    assert!(serde_json::from_value::<Packet>(v).is_err());
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(STAGE).unwrap();
    let mut batch = Packet {
        version: 3,
        raids: Vec::new(),
    };
    let build = |i: u8| {
        serde_json::from_value::<Packet>(json!({"version":3,"raids":[{"id":format!("{i:02x}").repeat(32),"revision":1,"day":day,"map":"customs","mode":"regular","role":"pmc","outcome":"survived","in_party":true,"duration_seconds":120,"quality":{"schema":1,"app":[0,6,2],"duration_source":1,"duration_seconds":120,"capture":{"ocr":1,"pages":[3,3,3,3],"unclassified":0,"dropped":0,"rows":0,"expected":0}},"stats":{"kills":1,"shots":10,"hits":2,"damage":100,"armor_damage":20,"fatal_hits":1,"accuracy_bp":2000,"meters":100,"xp":30,"pmc_level":10,"headshots":0,"xp_parts":{"combat":30},"victims":[],"details":[]}}]})).unwrap()
    };
    for i in 1..=100u8 {
        batch.raids.extend(build(i).raids)
    }
    assert_eq!(
        submit(&mut db, cred(1), batch, day, &[]),
        Err(StatusCode::PAYLOAD_TOO_LARGE)
    );
    assert_eq!(totals(&db), (0, 0, 0, 0));
    submit(&mut db, cred(1), build(1), day, &[]).unwrap();
    assert_eq!(totals(&db), (1, 1, 1, 120));
}

#[path = "erase.rs"]
pub(super) mod erase;
#[path = "operator.rs"]
mod operator;
#[path = "rights.rs"]
mod rights;
pub(crate) use erase::run_local_erase;
pub(crate) use operator::{
    run_anchor_init, run_clean_export, run_export, run_import_receipt, run_keygen,
    run_offhost_sign, run_owner_protection_check, run_restore, run_vault_gc, run_vault_incoming,
    run_vault_init,
};
pub(crate) use rights::{run_privacy_case_status, run_privacy_issue};
