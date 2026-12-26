//! Read-only rollover check. Never expose a sampled account in operator logs.
use crate::{
    now_ms, pve_feed,
    seasonal_operator::Cycle,
    seasonal_perks, seasonal_wire, tarkov_profile_parser,
    tracked_profile_sync::{self, Profile},
    tracked_pve_http::Source,
};
use serde_json::{Value, json};
use std::{io::Read, time::Duration};

pub(crate) const UNTAR_START: i64 = 1_798_232_400_000;

pub(crate) fn current_index(modified: Option<&str>, now: i64) -> bool {
    modified
        .and_then(|date| chrono::DateTime::parse_from_rfc2822(date).ok())
        .is_some_and(|date| (UNTAR_START..=now).contains(&date.timestamp_millis()))
}

#[test]
fn seasonal_index_requires_new_publication() {
    let now = UNTAR_START + 86_400_000;
    assert!(!current_index(None, now));
    assert!(!current_index(Some("Fri, 25 Dec 2026 20:59:59 GMT"), now));
    assert!(current_index(Some("Sat, 26 Dec 2026 01:00:00 GMT"), now));
    assert!(!current_index(Some("Sun, 27 Dec 2026 01:00:00 GMT"), now));
}

fn newest(input: &mut dyn Read, start: i64, now: i64) -> Option<(i64, i64)> {
    let mut latest = None;
    pve_feed::feed_entries(input, |key, raw| {
        if let Ok(aid) = key.parse::<i64>()
            && aid > 0
            && let Ok(value) = serde_json::from_str::<Value>(raw.get())
            && let Some(at) = tarkov_profile_parser::profile_updated_at(&value)
            && (start..=now).contains(&at)
        {
            latest = latest.max(Some((at, aid)));
        }
        Ok(())
    })
    .ok()?;
    latest
}

async fn probe() -> Option<Value> {
    let now = now_ms();
    let cycle = Cycle::settings(now)?;
    let source = Source::connect()?;
    let meta = seasonal_perks::document(&source, "").await?;
    let data = &meta["data"];
    let id = data["id"].as_str()?;
    let start = data["start"].as_i64()?;
    let end = data["end"].as_i64()?;
    if !seasonal_wire::valid_perk_id(id)
        || start < cycle.starts_at()
        || start >= cycle.starts_at() + 86_400_000
        || !(start..end).contains(&now)
    {
        return None;
    }
    let url = source.seasonal_profile_url(cycle.feed_url().clone());
    let mut feed = pve_feed::download(&source.client, &url, &pve_feed::Validators::default(), now)
        .await
        .ok()?;
    let (version, aid) = newest(feed.read()?, start.max(now - 86_400_000), now)?;
    let url = source.seasonal_profile_url(cycle.url(aid)?);
    let Profile::Found(raw) = tracked_profile_sync::fetch(&source.client, &url)
        .await
        .ok()?
    else {
        return None;
    };
    let parsed =
        seasonal_wire::parse(&serde_json::from_str(raw.get()).ok()?, &cycle.options()).ok()?;
    let profile = &parsed["profile"];
    if profile["aid"] != aid
        || !(version..=now_ms().min(end)).contains(&profile["profileUpdatedAt"].as_i64()?)
        || profile["lastAccessAt"].as_i64()? < start
    {
        return None;
    }
    Some(json!({"ready":true,"cycle":cycle.id(),"catalog":id,"start":start,"end":end}))
}

pub(crate) fn run() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("probe runtime");
    let report = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(60), probe())
            .await
            .ok()
            .flatten()
    });
    crate::log_json(&report.unwrap_or_else(|| json!({"ready":false})));
}

#[test]
fn seasonal_probe_requires_a_whole_feed_with_a_current_version() {
    let start = 1_798_232_400_000;
    for data in [
        r#"{}"#,
        r#"{"1":1798232399,"2":1798232410}"#,
        r#"{"1":1798232401,"#,
    ] {
        assert_eq!(newest(&mut data.as_bytes(), start, start + 5000), None);
    }
    let data = r#"{"4":1798232401,"2":1798232403000}"#;
    assert_eq!(
        newest(&mut data.as_bytes(), start, start + 5000),
        Some((start + 3000, 2))
    );
}
