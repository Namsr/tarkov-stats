//! Personalized leaderboard projection from a single publication snapshot.
use super::{
    Candidate, DbError, Fresh, Read, Scope, Subject, excluded_row, exclusions, fresh_row,
    insertion, live_counts, normalize_stats, pool, prepare_metadata, saved_row, snapshot, source,
    still_published, subject,
};
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::cmp::Ordering;

pub(super) struct Query<'a> {
    pub(super) sort: &'a str,
    pub(super) ascending: bool,
    pub(super) limit: usize,
    pub(super) aid: i64,
    pub(super) show_missing: bool,
}
#[derive(Clone, Copy)]
struct Key {
    fields: [f64; 5],
    stable: i64,
}
impl Key {
    fn new(fields: [f64; 5], aid: i64) -> Self {
        Self {
            fields,
            stable: -aid,
        }
    }
    fn scalar(value: f64, aid: i64) -> Self {
        Self::new([value, -1., -1., -1., -1.], aid)
    }
    fn precedes(self, other: Self) -> bool {
        self.fields
            .partial_cmp(&other.fields)
            .is_some_and(|o| o == Ordering::Greater)
            || self.fields == other.fields && self.stable > other.stable
    }
    fn bind(self, values: &mut Vec<Sql>) {
        values.extend(self.fields.map(Sql::Real));
        values.push(Sql::Integer(self.stable));
    }
}
fn candidate_key(
    candidate: &Candidate,
    input: &source::Source,
    scope: &Scope,
    sort: &str,
) -> Option<Key> {
    if sort == "primary" {
        return candidate.key.map(|key| Key::new(key, input.aid));
    }
    let active = input
        .activity_at
        .is_some_and(|at| at >= scope.cutoff as f64);
    if !active {
        return None;
    }
    let sample = input.matches.is_some_and(|n| n >= scope.minimum as f64);
    let value = match sort {
        "hours" => input.hours,
        "score" => candidate.stats["performanceScore"].as_f64(),
        "kd" if sample
            && input
                .kills
                .zip(input.deaths)
                .is_some_and(|(k, d)| k > 0. || d > 0.) =>
        {
            candidate.stats["kd"].as_f64()
        }
        "killsPerMatch" if sample => candidate.stats["killsPerMatch"].as_f64(),
        "kills" if sample => input.kills,
        _ => None,
    };
    value.map(|value| Key::scalar(value, input.aid))
}

struct Order {
    aid: i64,
    nickname: String,
    ordinal: i64,
    primary: Option<i64>,
    status: String,
    score: Option<f64>,
    stats: String,
    key: Key,
    primary_key: Option<Key>,
}
fn fields(row: &Row<'_>, at: usize) -> rusqlite::Result<Key> {
    Ok(Key {
        fields: [
            row.get(at)?,
            row.get(at + 1)?,
            row.get(at + 2)?,
            row.get(at + 3)?,
            row.get(at + 4)?,
        ],
        stable: row.get(at + 5)?,
    })
}
impl Order {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        let primary: Option<i64> = row.get(3)?;
        Ok(Self {
            aid: row.get(0)?,
            nickname: row.get(1)?,
            ordinal: row.get(2)?,
            primary,
            status: row.get(4)?,
            score: row.get(5)?,
            stats: row.get(6)?,
            key: fields(row, 7)?,
            primary_key: primary.map(|_| fields(row, 13)).transpose()?,
        })
    }
}
#[derive(Clone, Copy)]
enum Slice {
    Top(bool),
    One(i64),
    BeforeOrdinal(i64),
    AfterOrdinal(i64),
    BeforeKey(Key),
    AfterKey(Key),
}
struct Orders<'a> {
    db: &'a Connection,
    scope: &'a Scope,
    generation: i64,
    sort: &'a str,
    exclusions: &'a str,
    bans: Vec<i64>,
}
impl<'a> Orders<'a> {
    fn new(
        db: &'a Connection,
        scope: &'a Scope,
        generation: i64,
        sort: &'a str,
        exclusions: &'a str,
    ) -> rusqlite::Result<Self> {
        let bans = db
            .prepare(&format!(
                "SELECT o.ordinal FROM ({exclusions}) x CROSS JOIN leaderboard_order o
            ON o.scope=?1 AND o.generation=?2 AND o.sort=?4 AND o.aid=x.aid ORDER BY o.ordinal"
            ))?
            .query_map(params![scope.scope, generation, scope.cycle, sort], |row| {
                row.get(0)
            })?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        Ok(Self {
            db,
            scope,
            generation,
            sort,
            exclusions,
            bans,
        })
    }
    fn window(
        &self,
        window: Slice,
        limit: usize,
        except: Option<i64>,
    ) -> rusqlite::Result<Vec<Order>> {
        let mut bind = vec![
            Sql::Text(self.scope.scope.clone()),
            Sql::Integer(self.generation),
            self.scope.cycle.clone().map_or(Sql::Null, Sql::Text),
            Sql::Text(self.sort.into()),
            except.map_or(Sql::Null, Sql::Integer),
            Sql::Integer(limit as i64),
        ];
        let (predicate, sort) = match window {
            Slice::Top(reverse) => (
                "",
                if reverse {
                    "o.ordinal DESC"
                } else {
                    "o.ordinal ASC"
                },
            ),
            Slice::One(aid) => {
                bind.push(Sql::Integer(aid));
                ("AND o.aid=?7", "o.ordinal ASC")
            }
            Slice::BeforeOrdinal(ordinal) => {
                bind.push(Sql::Integer(ordinal));
                ("AND o.ordinal<?7", "o.ordinal DESC")
            }
            Slice::AfterOrdinal(ordinal) => {
                bind.push(Sql::Integer(ordinal));
                ("AND o.ordinal>?7", "o.ordinal ASC")
            }
            Slice::BeforeKey(key) => {
                key.bind(&mut bind);
                (
                    "AND (o.k1,o.k2,o.k3,o.k4,o.k5,o.stable_key)>(?7,?8,?9,?10,?11,?12)",
                    "o.k1 ASC,o.k2 ASC,o.k3 ASC,o.k4 ASC,o.k5 ASC,o.stable_key ASC",
                )
            }
            Slice::AfterKey(key) => {
                key.bind(&mut bind);
                (
                    "AND (o.k1,o.k2,o.k3,o.k4,o.k5,o.stable_key)<(?7,?8,?9,?10,?11,?12)",
                    "o.k1 DESC,o.k2 DESC,o.k3 DESC,o.k4 DESC,o.k5 DESC,o.stable_key DESC",
                )
            }
        };
        let sql=format!(
            "SELECT o.aid,m.nickname,o.ordinal,p.ordinal,m.status,m.score,m.stats_json,
               o.k1,o.k2,o.k3,o.k4,o.k5,o.stable_key,p.k1,p.k2,p.k3,p.k4,p.k5,p.stable_key
             FROM leaderboard_order o JOIN leaderboard_members m ON m.scope=o.scope AND m.generation=o.generation AND m.aid=o.aid
             LEFT JOIN leaderboard_order p ON p.scope=o.scope AND p.generation=o.generation AND p.aid=o.aid AND p.sort='primary'
             WHERE o.scope=?1 AND o.generation=?2 AND o.sort=?4 AND (?5 IS NULL OR o.aid<>?5)
               AND NOT EXISTS(SELECT 1 FROM ({}) x WHERE x.aid=o.aid) {predicate}
             ORDER BY {sort} LIMIT ?6",self.exclusions);
        self.db
            .prepare(&sql)?
            .query_map(params_from_iter(bind), Order::read)?
            .collect()
    }
    fn ordinal(&self, aid: i64) -> rusqlite::Result<Option<i64>> {
        self.db.query_row("SELECT ordinal FROM leaderboard_order WHERE scope=?1 AND generation=?2 AND sort=?3 AND aid=?4",
            params![self.scope.scope,self.generation,self.sort,aid],|r|r.get(0)).optional()
    }
}

#[derive(Clone, Copy)]
struct Overlay {
    key: Option<Key>,
    old: Option<i64>,
}
impl Overlay {
    fn position(self, ordinal: i64, key: Option<Key>, bans: &[i64]) -> i64 {
        ordinal
            - bans.partition_point(|b| *b <= ordinal) as i64
            - i64::from(self.old.is_some_and(|o| o <= ordinal))
            + i64::from(
                self.key
                    .zip(key)
                    .is_some_and(|(fresh, row)| fresh.precedes(row)),
            )
    }
}
const NONE: Overlay = Overlay {
    key: None,
    old: None,
};
struct Projection<'a> {
    selected: Overlay,
    primary: Overlay,
    bans: &'a [i64],
    primary_bans: &'a [i64],
    aid: i64,
    group_start: i64,
}
impl Projection<'_> {
    fn row(&self, order: &Order) -> Result<Value, DbError> {
        Ok(json!({
            "aid":order.aid,"nickname":order.nickname,
            "position":self.selected.position(order.ordinal,Some(order.key),self.bans),
            "primaryRank":order.primary.map(|o|self.primary.position(o,order.primary_key,self.primary_bans)),
            "groupStart":(order.status=="insufficient_sample").then_some(self.group_start),
            "status":order.status,"score":order.score,"stats":normalize_stats(&order.stats)?,"selected":order.aid==self.aid,
        }))
    }
    fn rows(&self, orders: &[Order]) -> Result<Vec<Value>, DbError> {
        orders.iter().map(|order| self.row(order)).collect()
    }
    fn around(
        &self,
        mut before: Vec<Order>,
        center: Value,
        after: Vec<Order>,
        reverse: bool,
    ) -> Result<Vec<Value>, DbError> {
        before.reverse();
        let count = before.len();
        let mut combined = self.rows(&before)?;
        combined.push(center);
        combined.extend(self.rows(&after)?);
        let start = count
            .saturating_sub(50)
            .min(combined.len().saturating_sub(100));
        let mut around = combined
            .into_iter()
            .skip(start)
            .take(100)
            .collect::<Vec<_>>();
        if reverse {
            around.reverse();
        }
        Ok(around)
    }
}
fn place(row: &Value) -> i64 {
    row["position"].as_i64().unwrap_or(i64::MAX)
}

pub(super) fn read(scope: &Scope, query: Query<'_>) -> Result<Read, DbError> {
    pool::with_db(scope, |db| read_db(db, scope, query))
}
fn read_db(db: &Connection, scope: &Scope, query: Query<'_>) -> Result<Read, DbError> {
    let tx = db.unchecked_transaction()?;
    let Some((publication, saved)) = snapshot(&tx, scope)? else {
        return Ok(Read::NotPublished);
    };
    let (generation, generated) = (publication.generation, publication.generated);
    let Query {
        sort,
        ascending,
        limit,
        aid,
        show_missing,
    } = query;
    let exclusions = exclusions(scope);
    let subject = subject(&tx, scope, generation, &saved, aid, exclusions)?;
    if matches!(subject, Subject::Incompatible) {
        return Ok(Read::TemporarilyUnavailable);
    }
    if matches!(subject, Subject::Published(None)) && !show_missing {
        tx.commit()?;
        return if still_published(db, scope, generation, generated)? {
            Ok(Read::NotFound)
        } else {
            Ok(Read::NotPublished)
        };
    }
    let (banned_ranked, banned_group) = live_counts(&tx, scope, generation, exclusions)?;
    let counts = subject.counts(
        publication.ranked - banned_ranked,
        publication.group - banned_group,
    );
    let primary = (sort != "primary")
        .then(|| Orders::new(&tx, scope, generation, "primary", exclusions))
        .transpose()?;
    let orders = Orders::new(&tx, scope, generation, sort, exclusions)?;
    let primary_bans = primary
        .as_ref()
        .map_or(orders.bans.as_slice(), |p| p.bans.as_slice());
    let mut projection = Projection {
        selected: NONE,
        primary: NONE,
        bans: &orders.bans,
        primary_bans,
        aid,
        group_start: counts.ranked + 1,
    };
    let fresh = if let Subject::Fresh(fresh) = &subject {
        let Fresh {
            previous,
            source,
            candidate,
        } = fresh.as_ref();
        let old = previous.as_ref().and_then(|p| p.ordinal);
        projection.primary = Overlay {
            key: candidate.key.map(|fields| Key::new(fields, aid)),
            old,
        };
        projection.selected = if sort == "primary" {
            projection.primary
        } else {
            Overlay {
                key: candidate_key(candidate, source, scope, sort),
                old: orders.ordinal(aid)?,
            }
        };
        Some((source, candidate))
    } else {
        None
    };
    let raw_top = orders.window(Slice::Top(ascending), limit + 1, fresh.map(|_| aid))?;
    let mut top = projection.rows(&raw_top)?;
    let mut around = None;
    let value = match (&subject, fresh) {
        (_, Some((source, candidate))) => {
            let primary = projection
                .primary
                .key
                .map(|key| {
                    insertion(
                        &tx,
                        scope,
                        generation,
                        aid,
                        key.fields,
                        projection.primary.old,
                        exclusions,
                    )
                })
                .transpose()?;
            if let Some(key) = projection.selected.key {
                let before = orders.window(Slice::BeforeKey(key), 99, Some(aid))?;
                let after = orders.window(Slice::AfterKey(key), 99, Some(aid))?;
                let position = before.first().map_or(1, |p| {
                    Overlay {
                        key: None,
                        old: projection.selected.old,
                    }
                    .position(p.ordinal, None, &orders.bans)
                        + 1
                });
                let fresh = fresh_row(
                    source,
                    candidate,
                    Some(position),
                    primary,
                    projection.group_start,
                );
                around = Some(projection.around(before, fresh.clone(), after, ascending)?);
                top.push(fresh.clone());
                top.sort_by(|left, right| {
                    if ascending {
                        place(right).cmp(&place(left))
                    } else {
                        place(left).cmp(&place(right))
                    }
                });
                Some(fresh)
            } else {
                Some(fresh_row(
                    source,
                    candidate,
                    None,
                    primary,
                    projection.group_start,
                ))
            }
        }
        (Subject::Excluded, None) => Some(excluded_row(aid)),
        (Subject::Published(Some(previous)), None) => {
            let selected = orders.window(Slice::One(aid), 1, None)?.pop();
            if let Some(row) = selected {
                let center = projection.row(&row)?;
                let before = orders.window(Slice::BeforeOrdinal(row.ordinal), 99, None)?;
                let after = orders.window(Slice::AfterOrdinal(row.ordinal), 99, None)?;
                around = Some(projection.around(before, center.clone(), after, ascending)?);
                Some(center)
            } else {
                let primary = previous
                    .ordinal
                    .map(|o| NONE.position(o, None, primary_bans));
                Some(saved_row(
                    aid,
                    previous,
                    None,
                    primary,
                    projection.group_start,
                )?)
            }
        }
        _ => None,
    };
    top.truncate(limit);
    let meta = prepare_metadata(&tx, scope, &publication, sort, counts, crate::now_ms())?;
    tx.commit()?;
    if still_published(db, scope, generation, generated)? {
        Ok(Read::Ready(
            json!({"meta":meta,"top":top,"around":around,"subject":value}),
        ))
    } else {
        Ok(Read::NotPublished)
    }
}
