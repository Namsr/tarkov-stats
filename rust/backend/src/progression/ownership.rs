//! Active-season ownership changes at publication boundaries, not at an
//! arbitrary response-cache TTL. Only one compact verified sample is retained.
use crate::{
    achievements::valid_baseline,
    cache::Loaded,
    compute::{Failure, Kind},
    storage::Storage,
};
use serde_json::{Value, json};
use std::sync::Arc;

struct Entry {
    cycle: String,
    generation: i64,
    at: i64,
    value: Option<Arc<Value>>,
}

impl Entry {
    fn read(&self, new: bool, stale: bool) -> Read {
        self.value
            .as_ref()
            .map_or(Read::NoSample, |value| Read::Ready {
                value: value.clone(),
                at: self.at,
                generation: self.generation,
                new,
                stale,
            })
    }
}

#[derive(Default)]
pub(crate) struct Latest(Option<Entry>);

pub(crate) enum Read {
    Ready {
        value: Arc<Value>,
        at: i64,
        generation: i64,
        new: bool,
        stale: bool,
    },
    NoSample,
}

impl Latest {
    pub(crate) fn read(&mut self, cycle: &str, now: i64) -> Option<Read> {
        self.current(cycle, now).or_else(|| {
            let old = self.0.as_ref().filter(|old| old.cycle == cycle)?;
            Some(old.read(false, true))
        })
    }

    fn current(&mut self, cycle: &str, now: i64) -> Option<Read> {
        let mut db = super::open()?;
        let tx = db.transaction().ok()?;
        // Do not select or parse the large timeline JSON on an unchanged generation.
        let (generation, at): (i64, i64) = tx
            .query_row(
                "SELECT g.generation,g.generated_at
            FROM progression_population_current c JOIN progression_population_generations g
            USING(mode,cycle_id,generation) WHERE c.mode='seasonal' AND c.cycle_id=? AND c.generated_at=g.generated_at",
                [cycle],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()?;
        if !(1..=9_007_199_254_740_991).contains(&generation) || !(1..=now).contains(&at) {
            return None;
        }
        let stale = now.saturating_sub(at) >= super::REFRESH_MS as i64;
        if let Some(saved) = self
            .0
            .as_ref()
            .filter(|e| e.cycle == cycle && e.generation == generation && e.at == at)
        {
            return Some(saved.read(false, stale));
        }
        let Some(value) = super::read_achievement_baseline_from(&tx, cycle, now) else {
            // A real first-generation partial result is distinct from an I/O
            // error: a previous durable answer must not invent a known sample.
            let no_sample:bool=tx.query_row("SELECT CASE WHEN json_valid(payload) THEN
                COALESCE(json_type(payload,'$.achievementBaseline')='null',0) ELSE 0 END
                FROM progression_population_generations WHERE mode='seasonal' AND cycle_id=? AND generation=?",
                rusqlite::params![cycle,generation],|r|r.get(0)).ok()?;
            if !no_sample {
                return None;
            }
            self.0 = Some(Entry {
                cycle: cycle.into(),
                generation,
                at,
                value: None,
            });
            return Some(Read::NoSample);
        };
        if !valid_baseline(
            &value,
            &json!({"kind":"achievement_baseline","mode":"seasonal"}),
        ) {
            return None;
        }
        let value = Arc::new(value);
        self.0 = Some(Entry {
            cycle: cycle.into(),
            generation,
            at,
            value: Some(value.clone()),
        });
        Some(Read::Ready {
            value,
            at,
            generation,
            new: true,
            stale,
        })
    }
}

fn unavailable() -> Failure {
    Failure {
        reason: "achievement_storage_unavailable",
        message: "Achievement baseline is unavailable".into(),
    }
}

pub(crate) async fn load(
    storage: &Storage,
    cycle: &str,
    key: String,
    now: i64,
) -> Result<Loaded, Failure> {
    let durable = format!("statistics-v1:{key}");
    let (value, at, cache, stale) = match storage.active_ownership(cycle.into(), now).await {
        Some(Read::NoSample) => return Err(unavailable()),
        Some(Read::Ready {
            value,
            at,
            generation,
            new,
            stale,
        }) => {
            if new {
                // Keep the established wrapper/key for archive/legacy readers
                // and order upgrades/concurrent refreshes by source generation.
                let saved = json!({"key":key,"value":value.as_ref(),"generatedAt":at,"ownershipGeneration":generation,
                                 "expiresAt":now as f64+Kind::AchievementBaseline.ttl_ms()});
                storage.write(durable, saved, now).await;
            }
            (
                Arc::unwrap_or_clone(value),
                at as f64,
                if new { "miss" } else { "hit" },
                stale,
            )
        }
        None => {
            let mut saved = storage.read(durable).await.ok_or_else(unavailable)?;
            let at = saved["generatedAt"]
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(unavailable)?;
            if saved["key"].as_str() != Some(&key)
                || !valid_baseline(
                    &saved["value"],
                    &json!({"kind":"achievement_baseline","mode":"seasonal"}),
                )
            {
                return Err(unavailable());
            }
            (saved["value"].take(), at, "hit", true)
        }
    };
    Ok(Loaded {
        value,
        cache,
        stale,
        generated_at: at,
        phases: None,
    })
}
