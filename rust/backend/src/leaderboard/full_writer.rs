//! Native, streamed full-generation commit. The input is already-calculated
//! candidate data; source selection and incremental orchestration are separate.
pub(super) mod incremental;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Read},
    path::Path,
    time::Duration,
};

const SCHEMA: &str = include_str!("snapshot_schema.sql");
const MAX_FRAME: u64 = 128 * 1024;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const MAX_ITEMS: usize = 4_000_000;
const MAX_INPUT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Token {
    generation: i64,
    generated_at: i64,
}
impl Token {
    pub(super) fn generation(self) -> i64 {
        self.generation
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Metadata {
    pub(super) formula_version: i64,
    pub(super) params: Value,
    pub(super) meta: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SourceCursor {
    pub(super) mode: String,
    pub(super) change_id: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Header {
    pub(super) scope: String,
    pub(super) metadata: Metadata,
    pub(super) started_at: i64,
    pub(super) generated_at: i64,
    // Required matching-generation handoff. A null token requests a first
    // publication; absence is not an implicit permission to overwrite.
    #[serde(deserialize_with = "nullable_token")]
    pub(super) expected_current: Option<Token>,
    pub(super) source_cursor: Option<SourceCursor>,
}
fn nullable_token<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Token>, D::Error> {
    Option::<Token>::deserialize(d)
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Member {
    pub(super) aid: i64,
    pub(super) nickname: String,
    pub(super) source_updated_at: i64,
    pub(super) source_revision: i64,
    pub(super) parser_version: i64,
    pub(super) metric_version: i64,
    pub(super) source_fingerprint: String,
    pub(super) status: String,
    pub(super) score: Option<f64>,
    pub(super) stats: Value,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Order {
    pub(super) sort: String,
    pub(super) aid: i64,
    pub(super) key: (f64, f64, f64, f64, f64, i64),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) ordinal: Option<i64>,
}
#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Record {
    Candidate {
        member: Member,
        #[serde(default)]
        orders: Vec<Order>,
    },
    Order {
        order: Order,
    },
    End {
        end: bool,
    },
}

pub(super) type Failure = Box<dyn std::error::Error>;
fn bad(message: &'static str) -> Failure {
    message.into()
}
fn positive(n: i64) -> bool {
    (1..=MAX_SAFE).contains(&n)
}
fn nonnegative(n: i64) -> bool {
    (0..=MAX_SAFE).contains(&n)
}
fn scope_valid(v: &str) -> bool {
    (1..=96).contains(&v.len())
        && v.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b':' | b'_' | b'-'))
}
fn header_ok(h: &Header) -> bool {
    scope_valid(&h.scope)
        && positive(h.metadata.formula_version)
        && nonnegative(h.started_at)
        && positive(h.generated_at)
        && h.expected_current
            .is_none_or(|t| positive(t.generation) && positive(t.generated_at))
        && h.source_cursor.as_ref().is_none_or(|t| {
            (matches!(t.mode.as_str(), "regular" | "pve" | "arena")
                || t.mode
                    .strip_prefix("seasonal:")
                    .is_some_and(|id| crate::config::cycle(id).as_deref() == Some(id)))
                && nonnegative(t.change_id)
        })
}
fn member_ok(m: &Member) -> bool {
    positive(m.aid)
        && m.nickname.len() <= 512
        && nonnegative(m.source_updated_at)
        && nonnegative(m.source_revision)
        && nonnegative(m.parser_version)
        && nonnegative(m.metric_version)
        && m.source_fingerprint.len() <= 256
        && matches!(
            m.status.as_str(),
            "ranked"
                | "insufficient_sample"
                | "missing_metrics"
                | "inactive"
                | "season_unverified"
                | "reference_unavailable"
                | "excluded"
        )
        && m.score.is_none_or(f64::is_finite)
        && m.stats.is_object()
}
fn order_ok(o: &Order) -> bool {
    positive(o.aid)
        && [o.key.0, o.key.1, o.key.2, o.key.3, o.key.4]
            .iter()
            .all(|v| v.is_finite())
        && (-MAX_SAFE..=MAX_SAFE).contains(&o.key.5)
        && o.ordinal.is_none_or(positive)
        && matches!(
            o.sort.as_str(),
            "primary" | "score" | "kd" | "killsPerMatch" | "kills" | "hours"
        )
}
fn line<R: BufRead, T: serde::de::DeserializeOwned>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> Result<Option<T>, Failure> {
    buf.clear();
    let n = reader.take(MAX_FRAME + 1).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(None);
    }
    if n as u64 > MAX_FRAME || !buf.ends_with(b"\n") {
        return Err(bad("leaderboard stream frame is incomplete or too large"));
    }
    Ok(Some(serde_json::from_slice(buf)?))
}
fn write(
    db: &mut Connection,
    header: Header,
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
) -> Result<Value, Failure> {
    publish(db, header, false, |push| {
        for _ in 0..MAX_ITEMS {
            match line(reader, buf)? {
                Some(Record::End { end: true }) if line::<_, Value>(reader, buf)?.is_none() => {
                    return Ok(());
                }
                Some(r @ (Record::Candidate { .. } | Record::Order { .. })) => push(r)?,
                _ => break,
            }
        }
        Err(bad("leaderboard snapshot missing a final end record"))
    })
}
pub(super) fn token(db: &Connection, scope: &str) -> rusqlite::Result<Option<Token>> {
    db.query_row(
        "SELECT generation,generated_at FROM leaderboard_current WHERE scope=?1",
        [scope],
        |r| {
            Ok(Token {
                generation: r.get(0)?,
                generated_at: r.get(1)?,
            })
        },
    )
    .optional()
}
pub(super) fn publish(
    db: &mut Connection,
    header: Header,
    track_start: bool,
    records: impl FnOnce(&mut dyn FnMut(Record) -> Result<(), Failure>) -> Result<(), Failure>,
) -> Result<Value, Failure> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = stage(&tx, header, track_start, records)?;
    tx.commit()?;
    Ok(result)
}
pub(super) fn stage(
    tx: &Connection,
    header: Header,
    track_start: bool,
    records: impl FnOnce(&mut dyn FnMut(Record) -> Result<(), Failure>) -> Result<(), Failure>,
) -> Result<Value, Failure> {
    if !header_ok(&header) {
        return Err(bad("invalid leaderboard snapshot header"));
    }
    tx.execute_batch(SCHEMA)?;
    let source_revision=tx.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('leaderboard_members') WHERE name='source_revision')",
        [],|r|r.get::<_,bool>(0))?;
    if !source_revision {
        tx.execute_batch(
            "ALTER TABLE leaderboard_members ADD COLUMN source_revision INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    let scope = header.scope.as_str();
    if token(tx, scope)? != header.expected_current {
        return Err(bad("leaderboard publication changed"));
    }
    if track_start {
        tx.execute(
            "INSERT INTO leaderboard_state(scope,last_started_at) VALUES (?,?) ON CONFLICT(scope)
            DO UPDATE SET last_started_at=excluded.last_started_at",
            params![scope, header.started_at],
        )?;
    }
    let latest = tx.query_row(
        "SELECT MAX(generation) FROM leaderboard_generations WHERE scope=?1",
        [scope],
        |r| r.get::<_, Option<i64>>(0),
    )?;
    let generation = header
        .generated_at
        .max(latest.unwrap_or(0).saturating_add(1));
    if !positive(generation) {
        return Err(bad("leaderboard generation limit reached"));
    }
    let (mut ranked, mut groups) = (0usize, 0usize);
    let mut unranked = BTreeSet::<String>::new();
    {
        let mut members=tx.prepare_cached("INSERT INTO leaderboard_members(scope,generation,aid,nickname,
            source_updated_at,source_revision,parser_version,metric_version,source_fingerprint,status,score,primary_rank,stats_json)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
        let mut orders=tx.prepare_cached("INSERT INTO leaderboard_order
            (scope,generation,sort,aid,ordinal,k1,k2,k3,k4,k5,stable_key) VALUES (?,?,?,?,?,?,?,?,?,?,?)")?;
        let mut insert_order = |o: Order| {
            if !order_ok(&o) {
                return Err(bad("invalid leaderboard order"));
            }
            orders.execute(params![
                scope, generation, o.sort, o.aid, o.ordinal, o.key.0, o.key.1, o.key.2, o.key.3,
                o.key.4, o.key.5
            ])?;
            if o.ordinal.is_none() {
                unranked.insert(o.sort);
            }
            Ok::<_, Failure>(())
        };
        let mut frames = 0;
        records(&mut |record| {
            frames += 1;
            if frames >= MAX_ITEMS {
                return Err(bad("leaderboard snapshot row limit reached"));
            }
            match record {
                Record::Candidate { member, orders } => {
                    if !member_ok(&member)
                        || orders.len() > 6
                        || orders.iter().any(|o| o.aid != member.aid)
                    {
                        return Err(bad("invalid leaderboard candidate"));
                    }
                    let ordinal = orders
                        .iter()
                        .find(|o| o.sort == "primary")
                        .and_then(|o| o.ordinal);
                    ranked += usize::from(member.status == "ranked");
                    groups += usize::from(member.status == "insufficient_sample");
                    members.execute(params![
                        scope,
                        generation,
                        member.aid,
                        member.nickname,
                        member.source_updated_at,
                        member.source_revision,
                        member.parser_version,
                        member.metric_version,
                        member.source_fingerprint,
                        member.status,
                        member.score,
                        ordinal,
                        member.stats.to_string()
                    ])?;
                    for order in orders {
                        insert_order(order)?;
                    }
                }
                Record::Order { mut order } => {
                    order.ordinal = None;
                    insert_order(order)?;
                }
                Record::End { .. } => return Err(bad("unexpected leaderboard end record")),
            }
            Ok(())
        })?;
    }
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM leaderboard_order o WHERE o.scope=?1 AND o.generation=?2 AND NOT EXISTS(
        SELECT 1 FROM leaderboard_members m WHERE m.scope=o.scope AND m.generation=o.generation AND m.aid=o.aid))",
        params![scope,generation],|r|r.get::<_,bool>(0))? {
        return Err(bad("leaderboard order without a candidate"));
    }
    if !unranked.is_empty() {
        assign_ordinals(tx, scope, generation, &unranked, false)?;
    }
    if unranked.contains("primary") {
        tx.execute("UPDATE leaderboard_members AS m SET primary_rank=(SELECT ordinal FROM leaderboard_order o
            WHERE o.scope=m.scope AND o.generation=m.generation AND o.sort='primary' AND o.aid=m.aid)
            WHERE scope=?1 AND generation=?2",params![scope,generation])?;
    }
    tx.execute(
        "INSERT INTO leaderboard_generations VALUES (?,?,?,?,?,?,?,?)",
        params![
            scope,
            generation,
            header.generated_at,
            header.metadata.formula_version,
            header.metadata.params.to_string(),
            ranked as i64,
            groups as i64,
            header.metadata.meta.to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO leaderboard_current VALUES (?,?,?) ON CONFLICT(scope) DO UPDATE SET
        generation=excluded.generation,generated_at=excluded.generated_at",
        params![scope, generation, header.generated_at],
    )?;
    for table in [
        "leaderboard_members",
        "leaderboard_order",
        "leaderboard_generations",
    ] {
        tx.execute(&format!("DELETE FROM {table} WHERE scope=?1 AND generation NOT IN
            (SELECT generation FROM leaderboard_generations WHERE scope=?1 ORDER BY generation DESC LIMIT 2)"),[scope])?;
    }
    finish(
        tx,
        scope,
        header.generated_at,
        header.started_at,
        header.source_cursor,
    )?;
    Ok(json!({
        "generation":generation,"generatedAt":header.generated_at,
        "rankedCount":ranked,"groupCount":groups
    }))
}
fn assign_ordinals(
    tx: &Connection,
    scope: &str,
    generation: i64,
    sorts: &BTreeSet<String>,
    permuting: bool,
) -> Result<(), Failure> {
    tx.execute_batch("CREATE TEMP TABLE leaderboard_rank_work(row_id INTEGER PRIMARY KEY, ordinal INTEGER NOT NULL)")?;
    for sort in sorts {
        tx.execute("INSERT INTO leaderboard_rank_work
                SELECT rowid,ROW_NUMBER() OVER(ORDER BY k1 DESC,k2 DESC,k3 DESC,k4 DESC,k5 DESC,stable_key DESC)
                FROM leaderboard_order WHERE scope=?1 AND generation=?2 AND sort=?3",params![scope,generation,sort])?;
        if permuting {
            tx.execute_batch(
                "UPDATE leaderboard_order AS t SET ordinal=NULL FROM leaderboard_rank_work AS w
                    WHERE t.rowid=w.row_id AND t.ordinal IS NOT w.ordinal",
            )?;
        }
        tx.execute_batch(
            "UPDATE leaderboard_order AS t SET ordinal=w.ordinal FROM leaderboard_rank_work AS w
                WHERE t.rowid=w.row_id AND t.ordinal IS NULL; DELETE FROM leaderboard_rank_work",
        )?;
    }
    tx.execute_batch("DROP TABLE leaderboard_rank_work")?;
    Ok(())
}
fn finish(
    tx: &Connection,
    scope: &str,
    at: i64,
    started_at: i64,
    source_cursor: Option<SourceCursor>,
) -> Result<(), Failure> {
    tx.execute("INSERT INTO leaderboard_state(scope,last_completed_at,last_duration_ms,last_error) VALUES (?,?,?,NULL)
        ON CONFLICT(scope) DO UPDATE SET last_completed_at=excluded.last_completed_at,last_duration_ms=excluded.last_duration_ms,last_error=NULL",
        params![scope,at,(at-started_at).max(0)])?;
    if let Some(cursor) = source_cursor {
        tx.execute(
            "INSERT INTO leaderboard_source_cursor(mode,change_id) VALUES (?,?)
            ON CONFLICT(mode) DO UPDATE SET change_id=MAX(change_id,excluded.change_id)",
            params![cursor.mode, cursor.change_id],
        )?;
    }
    Ok(())
}
pub(crate) fn run(delta: bool) -> i32 {
    let args = std::env::args_os().skip(2).collect::<Vec<_>>();
    let [raw, target]: [_; 2] = match args.try_into() {
        Ok(args) => args,
        Err(_) => {
            eprintln!("write-leaderboard-snapshot EXISTING_SQLITE INPUT_NDJSON");
            return 2;
        }
    };
    let path = Path::new(&raw);
    if !path.is_file() {
        eprintln!("leaderboard target must be an explicit existing SQLite file");
        return 2;
    }
    let mut buf = Vec::new();
    let result = (|| {
        let file = std::fs::File::open(target)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_INPUT_BYTES {
            return Err(bad("leaderboard stream requires a bounded staged file"));
        }
        let mut reader = BufReader::new(file);
        let header = line(&mut reader, &mut buf)?
            .ok_or_else(|| bad("missing leaderboard snapshot header"))?;
        let mut db = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(250))?;
        if delta {
            incremental::write(&mut db, header, &mut reader, &mut buf)
        } else {
            write(&mut db, header, &mut reader, &mut buf)
        }
    })();
    match result {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(error) => {
            eprintln!("leaderboard snapshot not published: {error}");
            1
        }
    }
}
