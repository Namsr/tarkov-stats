//! Native, streamed full-generation commit. The input is already-calculated
//! candidate data; source selection and incremental orchestration are separate.
mod incremental;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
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
struct Token {
    generation: i64,
    generated_at: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Metadata {
    formula_version: i64,
    params: Value,
    meta: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SourceCursor {
    mode: String,
    change_id: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Header {
    scope: String,
    metadata: Metadata,
    started_at: i64,
    generated_at: i64,
    // Required matching-generation handoff. A null token requests a first
    // publication; absence is not an implicit permission to overwrite.
    #[serde(deserialize_with = "nullable_token")]
    expected_current: Option<Token>,
    source_cursor: Option<SourceCursor>,
}
fn nullable_token<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Token>, D::Error> {
    Option::<Token>::deserialize(d)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Member {
    aid: i64,
    nickname: String,
    source_updated_at: i64,
    source_revision: i64,
    parser_version: i64,
    metric_version: i64,
    source_fingerprint: String,
    status: String,
    score: Option<f64>,
    stats: Value,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Order {
    sort: String,
    aid: i64,
    key: (f64, f64, f64, f64, f64, i64),
    #[serde(default)]
    ordinal: Option<i64>,
}
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Record {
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

type Failure = Box<dyn std::error::Error>;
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
    if !header_ok(&header) {
        return Err(bad("invalid leaderboard snapshot header"));
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    let source_revision=tx.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('leaderboard_members') WHERE name='source_revision')",
        [],|r|r.get::<_,bool>(0))?;
    if !source_revision {
        tx.execute_batch(
            "ALTER TABLE leaderboard_members ADD COLUMN source_revision INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    let scope = header.scope.as_str();
    let old = tx
        .query_row(
            "SELECT generation,generated_at FROM leaderboard_current WHERE scope=?1",
            [scope],
            |r| {
                Ok(Token {
                    generation: r.get(0)?,
                    generated_at: r.get(1)?,
                })
            },
        )
        .optional()?;
    if old != header.expected_current {
        return Err(bad("leaderboard publication changed"));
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
        let mut ended = false;
        for _ in 0..MAX_ITEMS {
            match line(reader, buf)? {
                Some(Record::Candidate { member, orders }) => {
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
                Some(Record::Order { mut order }) => {
                    order.ordinal = None;
                    insert_order(order)?;
                }
                Some(Record::End { end: true }) => {
                    ended = true;
                    break;
                }
                _ => break,
            }
        }
        if !ended || line::<_, Value>(reader, buf)?.is_some() {
            return Err(bad("leaderboard snapshot missing a final end record"));
        }
    }
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM leaderboard_order o WHERE o.scope=?1 AND o.generation=?2 AND NOT EXISTS(
        SELECT 1 FROM leaderboard_members m WHERE m.scope=o.scope AND m.generation=o.generation AND m.aid=o.aid))",
        params![scope,generation],|r|r.get::<_,bool>(0))? {
        return Err(bad("leaderboard order without a candidate"));
    }
    if !unranked.is_empty() {
        assign_ordinals(&tx, scope, generation, &unranked, false)?;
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
        &tx,
        scope,
        header.generated_at,
        header.started_at,
        header.source_cursor,
    )?;
    tx.commit()?;
    Ok(json!({"generation":generation,"rankedCount":ranked,"groupCount":groups}))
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
