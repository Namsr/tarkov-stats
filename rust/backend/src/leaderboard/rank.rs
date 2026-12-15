use super::{
    Counts, DbError, Scope, error, exclusions, live_counts, normalize_stats, open, parse_subject,
    prepare_metadata, snapshot, source, still_published, unavailable,
};
use axum::{
    Json,
    extract::{RawQuery, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    env,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::Semaphore;

#[path = "../../../shared/leaderboard_score.rs"]
pub(super) mod score;
const METRIC_VERSION: f64 = 7.;
const SCORE_VERSION: f64 = 1.;

struct Member {
    nickname: String,
    status: String,
    score: Option<f64>,
    stats: String,
    fingerprint: String,
    parser: f64,
    metric: f64,
    ordinal: Option<i64>,
}
impl Member {
    fn lookup(
        db: &Connection,
        scope: &Scope,
        generation: i64,
        aid: i64,
    ) -> rusqlite::Result<Option<Self>> {
        db.query_row(
            "SELECT m.nickname,m.status,m.score,m.stats_json,m.source_fingerprint,m.parser_version,m.metric_version,o.ordinal
             FROM leaderboard_members m LEFT JOIN leaderboard_order o
               ON o.scope=m.scope AND o.generation=m.generation AND o.aid=m.aid AND o.sort='primary'
             WHERE m.scope=?1 AND m.generation=?2 AND m.aid=?3",
            params![scope.scope,generation,aid], |row| Ok(Self{
                nickname:row.get(0)?,status:row.get(1)?,score:row.get(2)?,stats:row.get(3)?,
                fingerprint:row.get(4)?,parser:row.get(5)?,metric:row.get(6)?,ordinal:row.get(7)?,
            }),
        ).optional()
    }
    fn matches(&self, source: &source::Source) -> bool {
        self.parser == source.parser_version
            && self.metric == METRIC_VERSION
            && self.fingerprint == source.fingerprint()
    }
}

fn formula(raw: &Value) -> Option<score::Formula> {
    let keys = [
        "killsWeight",
        "kdWeight",
        "killsPerMatchWeight",
        "smoothing",
        "referenceTotalKills",
        "referenceKillsPerMatch",
        "referenceDeathsPerMatch",
    ];
    score::Formula::new(&keys.map(|key| raw[key].as_f64().unwrap_or(f64::NAN)))
}

struct Candidate {
    status: &'static str,
    score: Option<f64>,
    key: Option<[f64; 5]>,
    stats: Value,
}
impl Candidate {
    fn from_source(input: &source::Source, scope: &Scope, saved: &Value) -> Self {
        let active = input
            .activity_at
            .is_some_and(|at| at >= scope.cutoff as f64);
        let sample = input.matches.filter(|n| *n >= scope.minimum as f64);
        let complete = match (input.matches, input.kills, input.deaths, input.hours) {
            (Some(matches), Some(kills), Some(deaths), Some(hours))
                if score::count(matches)
                    && score::count(kills)
                    && score::count(deaths)
                    && score::metric(hours) =>
            {
                Some((matches, kills, deaths, hours))
            }
            _ => None,
        };
        let persisted = formula(&saved["formula"]);
        let performance = if active && sample.is_some() {
            complete.and_then(|(raids, kills, deaths, hours)| {
                let value = persisted.as_ref()?.score(raids, kills, deaths, hours);
                score::metric(value).then_some(value)
            })
        } else {
            None
        };
        let kd = input.kills.zip(input.deaths);
        let deathless = kd.is_some_and(|(_, d)| d == 0.);
        let kd_class = kd.map_or(0, |(kills, deaths)| {
            if deaths != 0. {
                1
            } else if kills > 0. {
                2
            } else {
                0
            }
        });
        let kd = kd.map(|(k, d)| if d == 0. { k } else { k / d });
        let kills_per_match = input
            .kills
            .zip(input.matches.filter(|m| *m > 0.))
            .map(|(k, m)| k / m);
        let arp = input.current_arp.or(input.best_arp);
        let arp_source = input
            .current_arp
            .map(|_| "current")
            .or(input.best_arp.map(|_| "best"));
        let mut status = if !active {
            "inactive"
        } else if scope.primary == "arp" {
            if !scope.confirmed {
                "season_unverified"
            } else if arp.is_none() {
                "missing_metrics"
            } else {
                "ranked"
            }
        } else if input.matches.is_none()
            || input.kills.is_none()
            || scope.primary == "performance" && complete.is_none()
        {
            "missing_metrics"
        } else if sample.is_none() {
            "insufficient_sample"
        } else if scope.primary == "performance" && saved["formula"].is_null() {
            "reference_unavailable"
        } else {
            "ranked"
        };
        let score = if status == "ranked" {
            match scope.primary {
                "arp" => arp,
                "killsPerMatch" => kills_per_match,
                _ => performance,
            }
        } else {
            None
        };
        if status == "ranked" && score.is_none() {
            status = "missing_metrics";
        }
        let key = score.map(|score| {
            if scope.primary == "arp" {
                [
                    score,
                    input.matches.unwrap_or(-1.),
                    f64::from(kd_class),
                    kd.unwrap_or(0.),
                    kills_per_match.unwrap_or(-1.),
                ]
            } else {
                [score, -1., -1., -1., -1.]
            }
        });
        Self {
            status,
            score,
            key,
            stats: json!({
                "raidsOrMatches":input.matches,"kills":input.kills,"deaths":input.deaths,"kd":kd,"performanceScore":performance,
                "deathless":deathless,"killsPerMatch":kills_per_match,"hours":input.hours,"prestige":input.prestige,
                "arp":arp,"currentArp":input.current_arp,"bestArp":input.best_arp,"arpSource":arp_source,
            }),
        }
    }
}

fn adjust_position(
    db: &Connection,
    scope: &Scope,
    generation: i64,
    ordinal: i64,
    exclusions: &str,
) -> rusqlite::Result<i64> {
    let banned: i64 = db.query_row(&format!(
        "SELECT COUNT(*) FROM ({exclusions}) x
         CROSS JOIN leaderboard_order o ON o.scope=?1 AND o.generation=?2 AND o.sort='primary' AND o.aid=x.aid
         WHERE o.ordinal<=?4"),
        params![scope.scope,generation,scope.cycle,ordinal], |r|r.get(0))?;
    Ok(ordinal - banned)
}

fn insertion(
    db: &Connection,
    scope: &Scope,
    generation: i64,
    aid: i64,
    [k1, k2, k3, k4, k5]: [f64; 5],
    old: Option<i64>,
    exclusions: &str,
) -> rusqlite::Result<i64> {
    let preceding: Option<i64> = db.query_row(&format!(
        "SELECT o.ordinal FROM leaderboard_order o WHERE o.scope=?1 AND o.generation=?2 AND o.sort='primary'
           AND (o.k1,o.k2,o.k3,o.k4,o.k5,o.stable_key) > (?4,?5,?6,?7,?8,?9) AND o.aid<>?10
           AND NOT EXISTS (SELECT 1 FROM ({exclusions}) x WHERE x.aid=o.aid)
         ORDER BY o.k1 ASC,o.k2 ASC,o.k3 ASC,o.k4 ASC,o.k5 ASC,o.stable_key ASC LIMIT 1"),
        params![scope.scope,generation,scope.cycle,k1,k2,k3,k4,k5,-aid,aid], |r|r.get(0),
    ).optional()?;
    match preceding {
        Some(ordinal) => Ok(adjust_position(db, scope, generation, ordinal, exclusions)?
            - i64::from(old.is_some_and(|o| o <= ordinal))
            + 1),
        None => Ok(1),
    }
}

enum Read {
    Ready(Value),
    NotPublished,
    NotFound,
    TemporarilyUnavailable,
}
mod page;
mod pool;

enum Subject {
    Excluded,
    Published(Option<Member>),
    Fresh(Box<Fresh>),
    Incompatible,
}
struct Fresh {
    previous: Option<Member>,
    source: source::Source,
    candidate: Candidate,
}
fn subject(
    db: &Connection,
    scope: &Scope,
    generation: i64,
    saved: &Value,
    aid: i64,
    exclusions: &str,
) -> Result<Subject, DbError> {
    let excluded: bool = db.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM ({exclusions}) x WHERE x.aid=?4)"),
        params![scope.scope, generation, scope.cycle, aid],
        |row| row.get(0),
    )?;
    if excluded {
        return Ok(Subject::Excluded);
    }
    let previous = Member::lookup(db, scope, generation, aid)?;
    let current = if saved["metricVersion"].as_f64() == Some(METRIC_VERSION) {
        source::find(db, scope, aid)?
    } else {
        None
    };
    let changed = current.filter(|s| !previous.as_ref().is_some_and(|p| p.matches(s)));
    let Some(source) = changed else {
        return Ok(Subject::Published(previous));
    };
    // Never mix fresh order keys into a publication from an incompatible engine.
    if saved["backend"] != "rust" || saved["nativeScoreVersion"].as_f64() != Some(SCORE_VERSION) {
        return Ok(Subject::Incompatible);
    }
    let candidate = Candidate::from_source(&source, scope, saved);
    Ok(Subject::Fresh(Box::new(Fresh {
        previous,
        source,
        candidate,
    })))
}

impl Subject {
    fn counts(&self, ranked: i64, group: i64) -> Counts {
        let (mut ranked, mut group) = (ranked, group);
        if let Self::Fresh(fresh) = self {
            let Fresh {
                previous,
                candidate,
                ..
            } = fresh.as_ref();
            ranked += i64::from(candidate.status == "ranked")
                - i64::from(previous.as_ref().is_some_and(|p| p.status == "ranked"));
            group += i64::from(candidate.status == "insufficient_sample")
                - i64::from(
                    previous
                        .as_ref()
                        .is_some_and(|p| p.status == "insufficient_sample"),
                );
        }
        Counts {
            ranked: ranked.max(0),
            group: group.max(0),
        }
    }
}

fn excluded_row(aid: i64) -> Value {
    json!({
        "aid":aid,"nickname":"","position":null,"primaryRank":null,"groupStart":null,"status":"excluded",
        "score":null,"selected":true,"stats":{"raidsOrMatches":null,"kills":null,"deaths":null,"kd":null,
          "deathless":false,"killsPerMatch":null,"hours":null,"prestige":null,"arp":null,"currentArp":null,
          "bestArp":null,"arpSource":null}
    })
}
fn fresh_row(
    source: &source::Source,
    candidate: &Candidate,
    position: Option<i64>,
    primary: Option<i64>,
    group_start: i64,
) -> Value {
    json!({"aid":source.aid,"nickname":if source.nickname.is_empty(){"Unknown"}else{&source.nickname},"position":position,"primaryRank":primary,
        "groupStart":(candidate.status=="insufficient_sample").then_some(group_start),
        "status":candidate.status,"score":candidate.score,"stats":candidate.stats,"selected":true})
}
fn saved_row(
    aid: i64,
    previous: &Member,
    position: Option<i64>,
    primary: Option<i64>,
    group_start: i64,
) -> Result<Value, DbError> {
    Ok(
        json!({"aid":aid,"nickname":previous.nickname,"position":position,"primaryRank":primary,
        "groupStart":(previous.status=="insufficient_sample").then_some(group_start),
        "status":previous.status,"score":previous.score,"stats":normalize_stats(&previous.stats)?,"selected":true}),
    )
}

fn read(scope: &Scope, aid: i64) -> Result<Read, DbError> {
    pool::with_db(scope, |db| read_db(db, scope, aid))
}
fn read_db(db: &Connection, scope: &Scope, aid: i64) -> Result<Read, DbError> {
    let tx = db.unchecked_transaction()?;
    let Some((publication, saved)) = snapshot(&tx, scope)? else {
        return Ok(Read::NotPublished);
    };
    let (generation, generated) = (publication.generation, publication.generated);
    let exclusions = exclusions(scope);
    let subject = subject(&tx, scope, generation, &saved, aid, exclusions)?;
    let (removed_ranked, removed_group) = live_counts(&tx, scope, generation, exclusions)?;
    let counts = subject.counts(
        publication.ranked - removed_ranked,
        publication.group - removed_group,
    );
    let group_start = counts.ranked + 1;
    let subject = match &subject {
        Subject::Incompatible => return Ok(Read::TemporarilyUnavailable),
        Subject::Excluded => excluded_row(aid),
        Subject::Fresh(fresh) => {
            let Fresh {
                previous,
                source,
                candidate,
            } = fresh.as_ref();
            let position = candidate
                .key
                .map(|key| {
                    insertion(
                        &tx,
                        scope,
                        generation,
                        aid,
                        key,
                        previous.as_ref().and_then(|p| p.ordinal),
                        exclusions,
                    )
                })
                .transpose()?;
            fresh_row(source, candidate, position, position, group_start)
        }
        Subject::Published(Some(previous)) => {
            let position = previous
                .ordinal
                .map(|o| adjust_position(&tx, scope, generation, o, exclusions))
                .transpose()?;
            saved_row(aid, previous, position, position, group_start)?
        }
        Subject::Published(None) => {
            tx.commit()?;
            return if still_published(db, scope, generation, generated)? {
                Ok(Read::NotFound)
            } else {
                Ok(Read::TemporarilyUnavailable)
            };
        }
    };
    let meta = prepare_metadata(&tx, scope, &publication, "primary", counts, crate::now_ms())?;
    tx.commit()?;
    if still_published(db, scope, generation, generated)? {
        Ok(Read::Ready(json!({"meta":meta,"subject":subject})))
    } else {
        Ok(Read::TemporarilyUnavailable)
    }
}

pub(super) async fn get_page(app: &crate::http::App, query: &str) -> Response {
    let (scope, sort, ascending, limit, aid) = match parse_subject(query, &app.config, true) {
        Ok((scope, sort, ascending, limit, Some(aid))) => (scope, sort, ascending, limit, aid),
        Ok(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_leaderboard_request",
                "aid is required",
            );
        }
        Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_leaderboard_request", &e),
    };
    let show_missing =
        url::form_urlencoded::parse(query.as_bytes()).any(|(key, _)| key == "arenaPeriod");
    submit(move || {
        page::read(
            &scope,
            page::Query {
                sort: &sort,
                ascending,
                limit,
                aid,
                show_missing,
            },
        )
    })
    .await
}

pub async fn get(State(app): State<Arc<crate::http::App>>, RawQuery(raw): RawQuery) -> Response {
    let (scope, aid) = match parse_subject(raw.as_deref().unwrap_or(""), &app.config, true) {
        Ok((scope, _, _, _, Some(aid))) => (scope, aid),
        Ok(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_leaderboard_request",
                "aid is required",
            );
        }
        Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_leaderboard_request", &e),
    };
    submit(move || read(&scope, aid)).await
}

async fn submit(job: impl FnOnce() -> Result<Read, DbError> + Send + 'static) -> Response {
    if env::var("LEADERBOARD_ENABLED").as_deref() == Ok("false")
        || env::var("SQLITE_PATH").map_or(true, |s| s.is_empty())
    {
        return unavailable("Leaderboard has not been published");
    }
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    let Ok(permit) = SLOTS.get_or_init(|| Semaphore::new(4)).try_acquire() else {
        return unavailable("Leaderboard is temporarily unavailable");
    };
    let job = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job()
    });
    match tokio::time::timeout(Duration::from_secs(6), job).await {
        Ok(Ok(Ok(Read::Ready(value)))) => {
            let mut response = Json(value).into_response();
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
            response
        }
        Ok(Ok(Ok(Read::NotPublished))) => unavailable("Leaderboard has not been published"),
        Ok(Ok(Ok(Read::NotFound))) => error(
            StatusCode::NOT_FOUND,
            "leaderboard_subject_not_found",
            "Player is not present in this leaderboard",
        ),
        _ => unavailable("Leaderboard is temporarily unavailable"),
    }
}
