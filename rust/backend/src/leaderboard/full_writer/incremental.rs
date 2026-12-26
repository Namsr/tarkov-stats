use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Delta {
    Change {
        aid: i64,
        member: Box<Option<Member>>,
        orders: Vec<Order>,
    },
    End {
        end: bool,
    },
}
#[derive(Clone, Debug)]
struct OldMember {
    nickname: String,
    updated: i64,
    parser: i64,
    metric: i64,
    fingerprint: String,
    status: String,
    score: Option<f64>,
    stats: String,
}
impl OldMember {
    fn same(&self, next: &Member) -> bool {
        self.nickname == next.nickname
            && self.updated == next.source_updated_at
            && self.parser == next.parser_version
            && self.metric == next.metric_version
            && self.fingerprint == next.source_fingerprint
            && self.status == next.status
            && self.score == next.score
            && serde_json::from_str::<Value>(&self.stats).is_ok_and(|v| v == next.stats)
    }
}
type SortKey = (f64, f64, f64, f64, f64, i64);
fn read_order(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, SortKey)> {
    Ok((
        row.get(0)?,
        (
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
        ),
    ))
}
fn group_counts(status: &str, ranked: &mut i64, groups: &mut i64, delta: i64) {
    if status == "ranked" {
        *ranked += delta;
    }
    if status == "insufficient_sample" {
        *groups += delta;
    }
}
pub(super) fn write(
    db: &mut Connection,
    header: Header,
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
) -> Result<Value, Failure> {
    publish(db, header, false, |emit| {
        for _ in 0..MAX_ITEMS {
            match line(reader, buf)? {
                Some(Delta::End { end: true }) if line::<_, Value>(reader, buf)?.is_none() => {
                    return Ok(());
                }
                Some(Delta::Change {
                    aid,
                    member,
                    orders,
                }) => emit(aid, *member, orders)?,
                _ => break,
            }
        }
        Err(bad("leaderboard delta missing a final end record"))
    })
}
pub(in super::super) fn publish(
    db: &mut Connection,
    header: Header,
    track_start: bool,
    rows: impl FnOnce(
        &mut dyn FnMut(i64, Option<Member>, Vec<Order>) -> Result<(), Failure>,
    ) -> Result<(), Failure>,
) -> Result<Value, Failure> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = stage(&tx, header, track_start, rows)?;
    tx.commit()?;
    Ok(result)
}
pub(in super::super) fn stage(
    tx: &Connection,
    header: Header,
    track_start: bool,
    rows: impl FnOnce(
        &mut dyn FnMut(i64, Option<Member>, Vec<Order>) -> Result<(), Failure>,
    ) -> Result<(), Failure>,
) -> Result<Value, Failure> {
    if !header_ok(&header) {
        return Err(bad("invalid leaderboard delta header"));
    }
    let Some(token) = header.expected_current else {
        return Err(bad("delta requires a current generation token"));
    };
    let scope = &header.scope;
    let generation = token.generation;
    if super::token(tx, scope)? != Some(token) {
        return Err(bad("leaderboard publication changed"));
    }
    if track_start {
        tx.execute(
            "INSERT INTO leaderboard_state(scope,last_started_at) VALUES (?,?) ON CONFLICT(scope)
            DO UPDATE SET last_started_at=excluded.last_started_at",
            params![scope, header.started_at],
        )?;
    }
    let (version, mut ranked, mut groups) = tx.query_row(
        "SELECT formula_version,ranked_count,group_count
        FROM leaderboard_generations WHERE scope=?1 AND generation=?2",
        params![scope, generation],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        },
    )?;
    if version != header.metadata.formula_version {
        return Err(bad("leaderboard delta requires the same formula version"));
    }
    let at = header
        .generated_at
        .max(token.generated_at.saturating_add(1));
    if !positive(at) {
        return Err(bad("leaderboard generation limit reached"));
    }
    let mut changed = 0usize;
    let mut touched = BTreeSet::<String>::new();
    let mut seen = BTreeSet::<i64>::new();
    {
        let mut member=tx.prepare_cached("SELECT nickname,source_updated_at,parser_version,metric_version,source_fingerprint,
            status,score,stats_json FROM leaderboard_members WHERE scope=?1 AND generation=?2 AND aid=?3")?;
        let mut orders=tx.prepare_cached("SELECT sort,k1,k2,k3,k4,k5,stable_key FROM leaderboard_order
            WHERE scope=?1 AND generation=?2 AND aid=?3 AND sort IN ('primary','score','kd','killsPerMatch','kills','hours')")?;
        let mut remove = tx.prepare_cached(
            "DELETE FROM leaderboard_members WHERE scope=?1 AND generation=?2 AND aid=?3",
        )?;
        let mut remove_order = tx.prepare_cached(
            "DELETE FROM leaderboard_order WHERE scope=?1 AND generation=?2 AND aid=?3 AND sort=?4",
        )?;
        let mut put=tx.prepare_cached("INSERT INTO leaderboard_members(scope,generation,aid,nickname,
            source_updated_at,source_revision,parser_version,metric_version,source_fingerprint,status,score,primary_rank,stats_json)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,NULL,?)")?;
        let mut put_order=tx.prepare_cached("INSERT INTO leaderboard_order(scope,generation,sort,aid,ordinal,k1,k2,k3,k4,k5,stable_key)
            VALUES (?,?,?,?,NULL,?,?,?,?,?,?)")?;
        let mut revision=tx.prepare_cached("UPDATE leaderboard_members SET source_revision=?4 WHERE scope=?1 AND generation=?2 AND aid=?3")?;
        rows(&mut |aid, next, next_orders| {
            if seen.len() >= MAX_ITEMS - 1 {
                return Err(bad("leaderboard delta row limit reached"));
            }
            if !positive(aid)
                || !seen.insert(aid)
                || next.as_ref().is_some_and(|m| m.aid != aid || !member_ok(m))
                || next_orders.len() > 6
                || next_orders
                    .iter()
                    .any(|o| o.aid != aid || !order_ok(o) || o.ordinal.is_some())
                || (next.is_none() && !next_orders.is_empty())
            {
                return Err(bad("invalid leaderboard delta candidate"));
            }
            let previous = member
                .query_row(params![scope, generation, aid], |r| {
                    Ok(OldMember {
                        nickname: r.get(0)?,
                        updated: r.get(1)?,
                        parser: r.get(2)?,
                        metric: r.get(3)?,
                        fingerprint: r.get(4)?,
                        status: r.get(5)?,
                        score: r.get(6)?,
                        stats: r.get(7)?,
                    })
                })
                .optional()?;
            if previous.is_none() && next.is_none() {
                return Ok(());
            }
            let stored = orders
                .query_map(params![scope, generation, aid], read_order)?
                .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
            let count = next_orders.len();
            let wanted = next_orders
                .into_iter()
                .map(|o| (o.sort, o.key))
                .collect::<BTreeMap<_, _>>();
            if wanted.len() != count {
                return Err(bad("duplicate leaderboard delta sort"));
            }
            let changed_sorts = stored
                .keys()
                .chain(wanted.keys())
                .filter(|sort| stored.get(*sort) != wanted.get(*sort))
                .collect::<BTreeSet<_>>();
            if let Some(ref new) = next
                && previous.as_ref().is_some_and(|old| old.same(new))
                && changed_sorts.is_empty()
            {
                revision.execute(params![scope, generation, aid, new.source_revision])?;
                return Ok(());
            }
            if let Some(old) = previous {
                group_counts(&old.status, &mut ranked, &mut groups, -1);
            }
            remove.execute(params![scope, generation, aid])?;
            if let Some(new) = next {
                group_counts(&new.status, &mut ranked, &mut groups, 1);
                put.execute(params![
                    scope,
                    generation,
                    aid,
                    new.nickname,
                    new.source_updated_at,
                    new.source_revision,
                    new.parser_version,
                    new.metric_version,
                    new.source_fingerprint,
                    new.status,
                    new.score,
                    new.stats.to_string()
                ])?;
            }
            for sort in changed_sorts {
                remove_order.execute(params![scope, generation, aid, sort])?;
                if let Some((a, b, c, d, e, key)) = wanted.get(sort) {
                    put_order.execute(params![scope, generation, sort, aid, a, b, c, d, e, key])?;
                }
                touched.insert(sort.clone());
            }
            changed += 1;
            Ok(())
        })?;
    }
    let started = std::time::Instant::now();
    if !touched.is_empty() {
        assign_ordinals(tx, scope, generation, &touched, true)?;
    }
    let ordinal_ms = if touched.is_empty() {
        0
    } else {
        started.elapsed().as_millis() as u64
    };
    tx.execute("UPDATE leaderboard_generations SET generated_at=?3,params_json=?4,meta_json=?5,ranked_count=?6,group_count=?7
        WHERE scope=?1 AND generation=?2",params![scope,generation,at,header.metadata.params.to_string(),
        header.metadata.meta.to_string(),ranked.max(0),groups.max(0)])?;
    tx.execute(
        "UPDATE leaderboard_current SET generated_at=?3 WHERE scope=?1 AND generation=?2",
        params![scope, generation, at],
    )?;
    finish(tx, scope, at, header.started_at, header.source_cursor)?;
    Ok(json!({
        "generation":generation,"generatedAt":at,
        "changedMembers":changed,"touchedSorts":touched.len(),"ordinalMs":ordinal_ms
    }))
}
