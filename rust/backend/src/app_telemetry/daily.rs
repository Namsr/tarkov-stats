//! Daily comparisons read only one indexed map/mode/day, never the whole archive.
use super::*;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Slice {
    day: i64, // UTC days since Unix epoch
    map: String,
    mode: String,
    role: String,
    cycle: Option<String>,
    in_party: Option<bool>,
}

#[derive(Default)]
struct Sample {
    // The covering table streams rows in installation order, including for
    // sparse categories. Count each installation once without a set per metric.
    last: Option<[u8; 16]>,
    users: usize,
    n: u64,
    sum: u64,
    denominator: u64,
}
impl Sample {
    fn add(&mut self, user: [u8; 16], value: u32, base: u32) {
        if self.last != Some(user) {
            self.users += 1;
            self.last = Some(user);
        }
        self.n += 1;
        self.sum += u64::from(value);
        self.denominator += u64::from(base);
    }
    fn result(&self) -> Option<Value> {
        (self.users>=5).then(||json!({"installations":self.users,"observations":self.n,
            "sum":self.sum,"denominator":self.denominator,"value":(self.denominator!=0).then(||self.sum as f64/self.denominator as f64)}))
    }
}

#[derive(Default)]
struct Report {
    total: Sample,
    xp: Sample,
    xp_values: Vec<u32>,
    party: Sample,
    survived: Sample,
    damage: Sample,
    accuracy: Sample,
    head: Sample,
    kd: Sample,
    levels: BTreeMap<u8, Sample>,
    weapons: BTreeMap<&'static str, Sample>,
}
impl Report {
    fn add(&mut self, row: &rusqlite::Row<'_>) -> rusqlite::Result<()> {
        let user: [u8; 16] = row.get(0)?;
        self.total.add(user, 1, 1);
        if let Some(p) = row.get::<_, Option<bool>>(1)? {
            self.party.add(user, p as u32, 1);
        }
        let outcome: Option<i64> = row.get(2)?;
        if let Some(o) = outcome {
            self.survived
                .add(user, u32::from(Some(o) == pos(OUTCOMES, "survived")), 1);
            if let Some(k) = row.get::<_, Option<u32>>(6)? {
                self.kd
                    .add(user, k, u32::from(Some(o) == pos(OUTCOMES, "killed")));
            }
        }
        if let Some(n) = row.get::<_, Option<u32>>(3)? {
            self.xp.add(user, n, 1);
            self.xp_values.push(n);
        }
        if let Some(level) = row.get::<_, Option<u8>>(4)? {
            self.levels
                .entry((level - 1) / 10)
                .or_default()
                .add(user, 1, 1);
        }
        if let Some(n) = row.get::<_, Option<u32>>(5)? {
            self.damage.add(user, n, 1);
        }
        if let (Some(shots), Some(hits)) = (
            row.get::<_, Option<u32>>(7)?.filter(|n| *n > 0),
            row.get::<_, Option<u32>>(8)?,
        ) {
            self.accuracy.add(user, hits, shots);
        }
        let zones: u32 = row.get(10)?;
        if zones > 0 {
            self.head.add(user, row.get(9)?, zones);
            self.head.n += u64::from(zones - 1);
        }
        let encoded = row
            .get_ref(11)?
            .as_blob()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let (pairs, rest) = encoded.as_chunks::<2>();
        if !rest.is_empty() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        for &pair in pairs {
            let id = u16::from_le_bytes(pair) as usize;
            let name = *codes()
                .get(id.wrapping_sub(1))
                .ok_or(rusqlite::Error::InvalidQuery)?;
            self.weapons.entry(name).or_default().add(user, 1, 1);
        }
        Ok(())
    }
    fn result(mut self) -> Option<Value> {
        if self.total.users < 5 {
            return None;
        }
        let xp = self.xp.result().map(|mut v| {
            let n = self.xp_values.len();
            let (left, mid, _) = self.xp_values.select_nth_unstable(n / 2);
            let low = if n.is_multiple_of(2) {
                left.iter().copied().max().unwrap_or(*mid)
            } else {
                *mid
            };
            v["median"] = json!((f64::from(low) + f64::from(*mid)) / 2.);
            v
        });
        let levels:Vec<_>=self.levels.iter().filter(|(_,s)|s.users>=5)
            .map(|(&bucket,s)|json!({"min":bucket*10+1,"max":(bucket*10+10).min(99),"raids":s.n,"installations":s.users})).collect();
        let weapons: Vec<_> = self
            .weapons
            .iter()
            .filter(|(_, s)| s.users >= 5)
            .map(|(weapon, s)| json!({"weapon":weapon,"kills":s.n,"installations":s.users}))
            .collect();
        Some(
            json!({"raids":self.total.n,"installations":self.total.users,"xp":xp,"levels":levels,"weapons":weapons,
            "party":self.party.result(),"survival":self.survived.result(),"damage":self.damage.result(),
            "hits_per_shot":self.accuracy.result(),"head_kill_share":self.head.result(),"kd":self.kd.result()}),
        )
    }
}
pub(super) fn summary(a: &App, db: &Connection, c: Credential, q: Slice, now: i64) -> R<Value> {
    verify(db, c)?;
    let bad = StatusCode::BAD_REQUEST;
    let mode = pos(MODES, &q.mode).ok_or(bad)?;
    let map = pos(MAPS, &q.map).ok_or(bad)?;
    if !ROLES.contains(&q.role.as_str()) || !(0..=now.div_euclid(DAY)).contains(&q.day) {
        return Err(bad);
    }
    let wipe_day = match q.cycle.as_deref() {
        Some(cycle) if mode == 3 => {
            let first = a.config.cycle_starts_at(cycle).ok_or(bad)?.div_euclid(DAY);
            if q.day < first {
                return Err(bad);
            }
            Some(q.day - first + 1)
        }
        None if mode != 3 => None,
        _ => return Err(bad),
    };
    let mut statement=db.prepare("SELECT install,party,outcome,xp,level,damage,kills,shots,hits,heads,zones,weapons FROM daily_facts WHERE day=?1 AND mode=?2 AND map=?3 AND cycle=?4 AND install<>?5 AND role=?6 AND (?7 IS NULL OR party=?7) ORDER BY install").map_err(unavailable)?;
    let mut rows = statement
        .query(params![
            q.day,
            mode,
            map,
            q.cycle.as_deref().unwrap_or(""),
            c.id.as_slice(),
            pos(ROLES, &q.role),
            q.in_party
        ])
        .map_err(unavailable)?;
    let mut report = Report::default();
    while let Some(row) = rows.next().map_err(unavailable)? {
        report.add(row).map_err(unavailable)?;
    }
    Ok(json!({"version":2,"day":q.day,"wipe_day":wipe_day,"community":report.result()}))
}
pub(super) async fn daily(
    State(a): State<App>,
    Extension(c): Extension<Credential>,
    Query(q): Query<Slice>,
) -> Response {
    job(a, c, false, move |a, db, c| {
        Ok(Json(summary(a, db, c, q, crate::now_ms())?).into_response())
    })
    .await
}
// Reuse the archive's append-only weapon IDs. Persist only the columns needed
// by this report. Nullable fields distinguish a missed screen from a real zero.
fn codes() -> &'static Vec<&'static str> {
    static CODES: std::sync::OnceLock<Vec<&str>> = std::sync::OnceLock::new();
    CODES.get_or_init(|| {
        include_str!("../telemetry_weapons_v1.txt")
            .lines()
            .collect()
    })
}
pub(super) fn project(
    db: &Connection,
    install: &[u8],
    id: &[u8],
    cycle: &str,
    key: Counts,
    r: &Raid,
) -> R<()> {
    let Some(role) = r.role.as_deref().and_then(|v| pos(ROLES, v)) else {
        return Ok(());
    };
    let mut weapons = Vec::new();
    let (mut heads, mut zones) = (0u32, 0u32);
    let st = r.stats.as_ref();
    if let Some(s) = st {
        for d in &s.details {
            if let Some(w) = &d.weapon {
                let code = pos(codes(), w)
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or(StatusCode::BAD_REQUEST)?;
                weapons.extend_from_slice(&code.to_le_bytes());
            }
            if let Some(z) = d.hit.as_deref() {
                zones += 1;
                heads += u32::from(matches!(
                    z,
                    "head"
                        | "head_neck"
                        | "head_throat"
                        | "eyes"
                        | "top"
                        | "jaw"
                        | "ears"
                        | "nape"
                        | "face"
                ));
            }
        }
    }
    let outcome = r
        .outcome
        .as_deref()
        .filter(|v| *v != "unknown")
        .and_then(|v| pos(OUTCOMES, v));
    db.prepare_cached("INSERT INTO daily_facts(day,mode,map,install,id,cycle,role,party,outcome,xp,level,damage,kills,shots,hits,heads,zones,weapons) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)").map_err(unavailable)?
    .execute(params![key.day,key.mode,key.map,install,id,cycle,role,r.in_party,outcome,
        st.and_then(|s|s.xp),st.and_then(|s|s.pmc_level),st.and_then(|s|s.damage),
        st.and_then(|s|s.kills),st.and_then(|s|s.shots),st.and_then(|s|s.hits),heads,zones,weapons]).map_err(unavailable)?;
    Ok(())
}

// Rebuild once inside the schema transaction, streaming the old archive.
// Failure leaves the previous database intact.
pub(super) fn migrate(db: &mut Connection) -> R<()> {
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(unavailable)?;
    if version == 2 {
        return Ok(());
    }
    if !matches!(version, 0 | 1) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let version: i64 = tx
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(unavailable)?;
    if version == 2 {
        return Ok(());
    }
    if !matches!(version, 0 | 1) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    tx.execute_batch(SCHEMA).map_err(unavailable)?;
    if version == 0 {
        let mut st = tx
            .prepare("SELECT install,id,revision,day,mode,map,cycle,data FROM raids")
            .map_err(unavailable)?;
        let mut rows = st.query([]).map_err(unavailable)?;
        while let Some(row) = rows.next().map_err(unavailable)? {
            let install: [u8; 16] = row.get(0).map_err(unavailable)?;
            let id: [u8; 32] = row.get(1).map_err(unavailable)?;
            let rev =
                u64::try_from(row.get::<_, i64>(2).map_err(unavailable)?).map_err(unavailable)?;
            let day = row.get(3).map_err(unavailable)?;
            let mode = row.get(4).map_err(unavailable)?;
            let map = row.get(5).map_err(unavailable)?;
            let cycle: String = row.get(6).map_err(unavailable)?;
            let bytes: Vec<u8> = row.get(7).map_err(unavailable)?;
            let raid = decode_fact(id, rev, map as usize, mode as usize, &bytes)?;
            project(
                &tx,
                &install,
                &id,
                &cycle,
                Counts {
                    day,
                    mode,
                    map,
                    ..Default::default()
                },
                &raid,
            )?;
        }
    }
    tx.execute_batch("DROP INDEX IF EXISTS raids_slice; PRAGMA user_version=2;")
        .map_err(unavailable)?;
    tx.commit().map_err(unavailable)
}
