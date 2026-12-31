//! Verified temporary-data erasure. No HTTP deletion API. The protected
//! operator holds intake, obtains an independently signed restore fence,
//! removes only still-linkable contributions and waits for a verified clean pair.
use super::super::gate::{self, AnchorState, PilotStore, Verified};
use super::*;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct EraseRequest {
    pub operation: String,
    pub store_id: String,
    pub base_serial: i64,
    pub base_digest: String,
}
impl EraseRequest {
    pub(super) fn valid(&self) -> bool {
        hex::<16>(&self.operation).is_some()
            && hex::<16>(&self.store_id).is_some()
            && (1..100000).contains(&self.base_serial)
            && hex::<32>(&self.base_digest).is_some()
    }
    pub(super) fn matches_base(&self, v: &Verified) -> bool {
        self.valid()
            && self.store_id == hex_string(&v.store)
            && self.base_serial == v.receipt.serial
            && self.base_digest == hex_string(&v.digest)
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct EraseFence {
    pub request: EraseRequest,
    pub completed_digest: Option<String>,
}
impl EraseFence {
    pub(crate) fn valid_for(&self, head: Option<&Verified>) -> bool {
        let Some(head) = head else { return false };
        if !self.request.valid() || self.request.store_id != hex_string(&head.store) {
            return false;
        }
        match &self.completed_digest {
            None => self.request.matches_base(head),
            Some(d) => {
                hex::<32>(d).is_some()
                    && head.receipt.serial > self.request.base_serial
                    && (head.receipt.serial > self.request.base_serial + 1
                        || d == &hex_string(&head.digest))
            }
        }
    }
    pub(crate) fn held(&self) -> bool {
        self.completed_digest.is_none()
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Pending {
    phase: i64,
    operation: [u8; 16],
    base_serial: i64,
    base_digest: [u8; 32],
    // Pending only. Scrubbed to zero in the same commit as redaction.
    expected_facts: i64,
}
impl Pending {
    fn new(req: &EraseRequest) -> R<Self> {
        if !req.valid() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(Self {
            phase: 1,
            operation: hex::<16>(&req.operation).ok_or(StatusCode::BAD_REQUEST)?,
            base_serial: req.base_serial,
            base_digest: hex::<32>(&req.base_digest).ok_or(StatusCode::BAD_REQUEST)?,
            expected_facts: 0,
        })
    }
    pub(super) fn matches(&self, req: &EraseRequest) -> bool {
        req.valid()
            && hex_string(&self.operation) == req.operation
            && self.base_serial == req.base_serial
            && hex_string(&self.base_digest) == req.base_digest
    }
    fn same_operation(&self, other: &Self) -> bool {
        self.operation == other.operation
            && self.base_serial == other.base_serial
            && self.base_digest == other.base_digest
            && self.expected_facts == other.expected_facts
    }
    fn done(&self) -> bool {
        self.phase == 2
    }
    pub(super) fn request(&self, store: [u8; 16]) -> EraseRequest {
        EraseRequest {
            operation: hex_string(&self.operation),
            store_id: hex_string(&store),
            base_serial: self.base_serial,
            base_digest: hex_string(&self.base_digest),
        }
    }
}
pub(super) fn state(db: &Connection) -> R<Option<Pending>> {
    let v: Option<Pending> = db
        .query_row(
            "SELECT phase,operation,base_serial,base_digest,expected_facts FROM erase_control WHERE id=1",
            [],
            |r| {
                Ok(Pending {
                    phase: r.get(0)?,
                    operation: r.get(1)?,
                    base_serial: r.get(2)?,
                    base_digest: r.get(3)?,
                    expected_facts:r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(unavailable)?;
    if v.as_ref().is_some_and(|p| {
        !matches!(p.phase, 1 | 2)
            || !(1..100000).contains(&p.base_serial)
            || p.expected_facts < 0
            || (p.done() && p.expected_facts != 0)
    }) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(v)
}
pub(crate) fn require_idle(stage: &Connection, registry: &Connection) -> R<()> {
    if state(stage)?.is_some() || state(registry)?.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
/// A bundle may be normal or a completed redaction pair. Never export a
/// partial or mismatched two-database transaction.
pub(super) fn snapshot_state(stage: &Connection, registry: &Connection) -> R<Option<Pending>> {
    match (state(stage)?, state(registry)?) {
        (None, None) => Ok(None),
        (Some(a), Some(b)) if a.done() && b.done() && a.same_operation(&b) => Ok(Some(a)),
        _ => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}
fn marker(tx: &Transaction<'_>, p: &Pending, registry: bool) -> R<()> {
    tx.execute(
        "INSERT INTO erase_control VALUES(1,1,?1,?2,?3,?4)",
        params![
            p.operation.as_slice(),
            p.base_serial,
            p.base_digest.as_slice(),
            p.expected_facts
        ],
    )
    .map_err(unavailable)?;
    bump(tx, registry)
}
fn bump(tx: &Transaction<'_>, registry: bool) -> R<()> {
    let sql = if registry {
        "UPDATE registry_control SET seq=seq+1 WHERE id=1"
    } else {
        "UPDATE continuity SET seq=seq+1 WHERE id=1"
    };
    if tx.execute(sql, []).map_err(unavailable)? != 1 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn phase_done(tx: &Transaction<'_>, p: &Pending, registry: bool) -> R<()> {
    if tx.execute("UPDATE erase_control SET phase=2,expected_facts=0 WHERE id=1 AND phase=1 AND operation=?1 AND base_serial=?2 AND base_digest=?3 AND expected_facts=?4", params![p.operation.as_slice(),p.base_serial,p.base_digest.as_slice(),p.expected_facts]).map_err(unavailable)?!=1 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    bump(tx, registry)
}
type VerifiedCaseRow = (i64, i64, Option<i64>, Option<[u8; 16]>);
fn verify_case(registry: &Connection, p: &Pending, now: i64) -> R<[u8; 16]> {
    let row:Option<VerifiedCaseRow>=registry.query_row("SELECT created_ms,challenge_expires_ms,confirmed_ms,credential_id FROM privacy_cases WHERE case_id=?1 AND purpose='erase'",[p.operation.as_slice()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(unavailable)?;
    let Some((created, expires, Some(confirmed), Some(subject))) = row else {
        return Err(StatusCode::GONE);
    };
    if created <= rights::privacy_floor(registry)?
        || created < 0
        || created.checked_add(DAY) != Some(expires)
        || confirmed < created
        || confirmed > expires
        || now < confirmed
        || created.div_euclid(DAY) < now.div_euclid(DAY) - 7
    {
        return Err(StatusCode::GONE);
    }
    let valid:bool=registry.query_row("SELECT EXISTS(SELECT 1 FROM registrations WHERE credential_id=?1 AND length(hash)=32 AND coalesce(last_active,first_day) BETWEEN ?2 AND ?3)",params![subject.as_slice(),now.div_euclid(DAY)-90,now.div_euclid(DAY)],|r|r.get(0)).map_err(unavailable)?;
    if !valid {
        return Err(StatusCode::GONE);
    }
    Ok(subject)
}
pub(super) fn start_pair(
    stage: &mut Connection,
    registry: &mut Connection,
    req: &EraseRequest,
    now: i64,
) -> R<()> {
    let mut p = Pending::new(req)?;
    require_retention_safe(stage)?;
    if pending_archive(stage)?.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let subject = verify_case(registry, &p, now)?;
    // Registry first: crash between the two transactions still blocks all
    // writes. Never replace the originally verified linked-fact count on
    // resume; otherwise normal TTL could silently hide an unfulfilled request.
    match (state(stage)?, state(registry)?) {
        (None, None) => {
            let counts = rights::linked_counts(stage, &subject)?;
            p.expected_facts = counts
                .staged
                .checked_add(counts.weekly)
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            let tx = registry
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(unavailable)?;
            marker(&tx, &p, true)?;
            tx.commit().map_err(unavailable)?;
        }
        (None, Some(b)) if !b.done() && b.matches(req) => p = b,
        (Some(a), Some(b)) if !a.done() && !b.done() && a.matches(req) && a == b => return Ok(()),
        _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
    }
    let tx = stage
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    marker(&tx, &p, false)?;
    tx.commit().map_err(unavailable)
}
fn retired_tag(id: &[u8; 16]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"tarkovstats-app/v3/erased-credential/temporary/v1\0");
    h.update(id);
    h.finalize().into()
}
pub(super) fn credential_retired(registry: &Connection, id: &[u8; 16], today: i64) -> R<bool> {
    registry
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM erased_credentials WHERE tag=?1 AND until_day>=?2)",
            params![retired_tag(id).as_slice(), today],
            |r| r.get(0),
        )
        .map_err(unavailable)
}
fn quota_consistent(tx: &Transaction<'_>, day: i64) -> R<()> {
    let (a,e,scoped):(i64,i64,i64)=tx.query_row("SELECT accepted,erased_accepted,(SELECT coalesce(sum(accepted),0) FROM receipt_quota WHERE day=?1) FROM receipt_totals WHERE day=?1",[day],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(unavailable)?;
    if e < 0 || scoped < 0 || e.checked_add(scoped) != Some(a) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
const CLOSED_DAY_SCAN: &str = "SELECT slot,mode,map,role,cycle,outcome,kills,seconds,xp,extras,day,week_tag AS tag FROM week_pending WHERE day=?1 ORDER BY slot";
const OPEN_DAY_SCAN: &str = "SELECT day_slot,mode,map,role,cycle,outcome,kills,seconds,xp,extras,day,day_tag,week_slot,week_tag FROM staged_events WHERE day=?1 ORDER BY day_slot";
#[allow(deprecated)]
fn rebuild_day(tx: &Transaction<'_>, day: i64, removed: i64) -> R<()> {
    let p = day_period(day);
    let wp = week_period(day);
    let week_key = verified_period_key(tx, &wp)?;
    // Existing week candidate must never have sealed while its linked
    // contributions remain. A committed archive is never eligible.
    let cursor: i64 = tx
        .query_row(
            "SELECT closed_through FROM archive_control WHERE id=1",
            [],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    let week_closed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM closed_periods WHERE kind='week' AND first_day=?1 AND last_day=?2)",params![wp.first,wp.last],|r|r.get(0)).map_err(unavailable)?;
    if day <= cursor || week_closed || removed <= 0 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let water: i64 = tx
        .query_row("SELECT day FROM sealed_watermark WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(unavailable)?;
    let sealed = day <= water;
    let raw_counts:(i64,i64)=tx.query_row("SELECT (SELECT count(*) FROM staged_events WHERE day=?1),(SELECT count(*) FROM week_pending WHERE day=?1)",[day],|r|Ok((r.get(0)?,r.get(1)?))).map_err(unavailable)?;
    let marker:Option<(i64,[u8;32])>=tx.query_row("SELECT facts,evidence FROM closed_periods WHERE kind='day' AND first_day=?1 AND last_day=?1",[day],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(unavailable)?;
    let original: i64 = tx
        .query_row(
            "SELECT coalesce(sum(raids),0) FROM daily_totals WHERE day=?1",
            [day],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    if sealed {
        let Some((facts, evidence)) = marker else {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        };
        if raw_counts.0 != 0
            || raw_counts.1.checked_add(removed) != Some(facts)
            || original != facts
            || period_evidence_digest(tx, &p)? != evidence
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let day_key_exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM period_keys WHERE kind='day' AND first_day=?1)",
                [day],
                |r| r.get(0),
            )
            .map_err(unavailable)?;
        if day_key_exists {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else if marker.is_some()
        || raw_counts.1 != 0
        || raw_counts.0.checked_add(removed) != Some(original)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Rebuild only this affected day from authenticated remaining raw facts.
    // Other days, previously sealed weeks and durable archive bytes are untouched.
    tx.execute("DELETE FROM daily_totals WHERE day=?1", [day])
        .map_err(unavailable)?;
    tx.execute("DELETE FROM daily_extra WHERE day=?1", [day])
        .map_err(unavailable)?;
    let day_key = if sealed {
        None
    } else {
        Some(verified_period_key(tx, &p)?)
    };
    let mut scan = tx
        .prepare(if sealed {
            CLOSED_DAY_SCAN
        } else {
            OPEN_DAY_SCAN
        })
        .map_err(unavailable)?;
    let mut rows = scan.query([day]).map_err(unavailable)?;
    let mut count = 0i64;
    while let Some(r) = rows.next().map_err(unavailable)? {
        let slot: [u8; 32] = r.get(0).map_err(unavailable)?;
        let mode: i64 = r.get(1).map_err(unavailable)?;
        let map: i64 = r.get(2).map_err(unavailable)?;
        let role: i64 = r.get(3).map_err(unavailable)?;
        let cycle: String = r.get(4).map_err(unavailable)?;
        let outcome: i64 = r.get(5).map_err(unavailable)?;
        let kills: Option<i64> = r.get(6).map_err(unavailable)?;
        let seconds: Option<i64> = r.get(7).map_err(unavailable)?;
        let xp: Option<i64> = r.get(8).map_err(unavailable)?;
        let encoded: Vec<u8> = r.get(9).map_err(unavailable)?;
        let row_day: i64 = r.get(10).map_err(unavailable)?;
        let tag: [u8; 16] = r.get(11).map_err(unavailable)?;
        let phase = || PhaseFact {
            mode,
            map,
            role,
            cycle: &cycle,
            outcome,
            kills,
            seconds,
            xp,
            encoded: &encoded,
        };
        let primary = day_key.as_ref().unwrap_or(&week_key);
        if row_day != day
            || ring::constant_time::verify_slices_are_equal(
                &tag,
                &phase_tag(primary, &slot, day, phase()),
            )
            .is_err()
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if !sealed {
            let ws: [u8; 32] = r.get(12).map_err(unavailable)?;
            let wt: [u8; 16] = r.get(13).map_err(unavailable)?;
            if ring::constant_time::verify_slices_are_equal(
                &wt,
                &phase_tag(&week_key, &ws, day, phase()),
            )
            .is_err()
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        let f = Fact {
            mode,
            map,
            role,
            cycle,
            cycle_first: 0,
            cycle_last: 0,
            outcome,
            kills,
            seconds,
            xp,
            extras: row_extras(encoded, 9).map_err(unavailable)?,
        };
        adjust(tx, day, &f, 1)?;
        count += 1;
    }
    drop(rows);
    drop(scan);
    if count != raw_counts.0 + raw_counts.1 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if sealed {
        // Within one day, the week token has exactly the same per-credential
        // partition as the expired day token. Never regenerate that day key.
        for table in ["privacy_counts", "extra_privacy", "rank_hist"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE kind='day' AND first_day=?1 AND last_day=?1"),
                [day],
            )
            .map_err(unavailable)?;
        }
        if materialize_rows(tx, &p, &week_key, CLOSED_DAY_SCAN)? != count {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let evidence = period_evidence_digest(tx, &p)?;
        if tx.execute("UPDATE closed_periods SET facts=?1,evidence=?2 WHERE kind='day' AND first_day=?3 AND last_day=?3",params![count,evidence.as_slice(),day]).map_err(unavailable)?!=1 {return Err(StatusCode::SERVICE_UNAVAILABLE);}
    }
    Ok(())
}
pub(super) fn redact_stage(stage: &mut Connection, p: &Pending, subject: &[u8; 16]) -> R<()> {
    require_retention_safe(stage)?;
    if pending_archive(stage)?.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let old = rights::linked_counts(stage, subject)?;
    // A linked day can move to weekly carry while intake is held. But if it
    // became impossible to identify a previously linked fact (weekly TTL or
    // corruption), cannot honestly certify it was erased: stay held, no archive.
    if old.staged.checked_add(old.weekly) != Some(p.expected_facts) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    stage
        .pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let tx = stage
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    if state(&tx)?.as_ref() != Some(p) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let periods = {
        let mut st = tx
            .prepare("SELECT kind,first_day,last_day FROM period_keys ORDER BY kind,first_day")
            .map_err(unavailable)?;
        st.query_map([], |r| {
            Ok(Period {
                kind: r.get(0)?,
                first: r.get(1)?,
                last: r.get(2)?,
            })
        })
        .map_err(unavailable)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(unavailable)?
    };
    if periods.len() > 100 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut days = std::collections::BTreeMap::<i64, i64>::new();
    let mut removed = rights::LinkedCounts::default();
    for period in periods {
        let slot = rights::saved_slot(&verified_period_key(&tx, &period)?, subject);
        match period.kind.as_str() {
            "day" if period.first == period.last => {
                let n = tx
                    .execute(
                        "DELETE FROM staged_events WHERE day=?1 AND day_slot=?2",
                        params![period.first, slot.as_slice()],
                    )
                    .map_err(unavailable)? as i64;
                if n > 0 {
                    *days.entry(period.first).or_default() += n;
                    removed.staged += n;
                }
            }
            "week" if period.last == period.first + 6 => {
                let affected = {
                    let mut st=tx.prepare("SELECT day,count(*) FROM week_pending WHERE day BETWEEN ?1 AND ?2 AND slot=?3 GROUP BY day").map_err(unavailable)?;
                    st.query_map(params![period.first, period.last, slot.as_slice()], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                    })
                    .map_err(unavailable)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(unavailable)?
                };
                let n = tx
                    .execute(
                        "DELETE FROM week_pending WHERE day BETWEEN ?1 AND ?2 AND slot=?3",
                        params![period.first, period.last, slot.as_slice()],
                    )
                    .map_err(unavailable)? as i64;
                if affected.iter().map(|x| x.1).sum::<i64>() != n {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
                for (d, c) in affected {
                    *days.entry(d).or_default() += c;
                }
                removed.weekly += n;
            }
            "quota" if period.first == period.last => {
                let n: Option<i64> = tx
                    .query_row(
                        "SELECT accepted FROM receipt_quota WHERE day=?1 AND slot=?2",
                        params![period.first, slot.as_slice()],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(unavailable)?;
                if let Some(n) = n {
                    quota_consistent(&tx, period.first)?;
                    if tx.execute("UPDATE receipt_totals SET erased_accepted=erased_accepted+?1 WHERE day=?2",params![n,period.first]).map_err(unavailable)?!=1
                        || tx.execute("DELETE FROM receipt_quota WHERE day=?1 AND slot=?2",params![period.first,slot.as_slice()]).map_err(unavailable)?!=1 {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    quota_consistent(&tx, period.first)?;
                    removed.receipt_days += 1;
                }
            }
            _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
        }
    }
    if removed != old || days.len() > GRACE as usize + 7 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    for (day, n) in days {
        rebuild_day(&tx, day, n)?;
    }
    phase_done(&tx, p, false)?;
    tx.commit().map_err(unavailable)?;
    checkpoint_secure(stage)?;
    if rights::linked_counts(stage, subject)? != rights::LinkedCounts::default() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn redact_registry(registry: &mut Connection, p: &Pending, subject: &[u8; 16], now: i64) -> R<()> {
    registry
        .pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let tx = registry
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    if state(&tx)?.as_ref() != Some(p) || verify_case(&tx, p, now)? != *subject {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let until = now
        .div_euclid(DAY)
        .checked_add(GRACE)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    tx.execute(
        "INSERT INTO erased_credentials VALUES(?1,?2)",
        params![retired_tag(subject).as_slice(), until],
    )
    .map_err(unavailable)?;
    if tx
        .execute(
            "DELETE FROM registrations WHERE credential_id=?1",
            [subject.as_slice()],
        )
        .map_err(unavailable)?
        != 1
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    tx.execute(
        "DELETE FROM privacy_cases WHERE credential_id=?1",
        [subject.as_slice()],
    )
    .map_err(unavailable)?;
    // Aggregate activity counts and all consumed receipt budgets are preserved.
    pilot_registry_state(&tx)?;
    phase_done(&tx, p, true)?;
    tx.commit().map_err(unavailable)?;
    checkpoint_secure(registry)
}
fn apply_pair(
    stage: &mut Connection,
    registry: &mut Connection,
    req: &EraseRequest,
    now: i64,
) -> R<()> {
    let a = state(stage)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let b = state(registry)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if !a.matches(req)
        || !b.matches(req)
        || (b.done() && !a.done())
        || (!a.done() && a.expected_facts != b.expected_facts)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if b.done() {
        checkpoint_secure(stage)?;
        checkpoint_secure(registry)?;
        return Ok(());
    }
    let subject = verify_case(registry, &b, now)?;
    if !a.done() {
        redact_stage(stage, &a, &subject)?;
    } else if rights::linked_counts(stage, &subject)? != rights::LinkedCounts::default() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Checkpoint both before publishing a clean pair, including crash resumes.
    checkpoint_secure(stage)?;
    redact_registry(registry, &b, &subject, now)?;
    checkpoint_secure(registry)
}
pub(super) fn validate_finish(
    stage: &Connection,
    registry: &Connection,
    anchor: &AnchorState,
    v: &Verified,
) -> R<()> {
    let a = state(stage)?;
    let b = state(registry)?;
    if a.is_none() && b.is_none() {
        return Ok(());
    }
    let f = anchor
        .erasure
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if f.held()
        || !f.valid_for(Some(v))
        || v.receipt.serial != f.request.base_serial + 1
        || a.as_ref()
            .is_some_and(|p| !p.done() || !p.matches(&f.request))
        || b.as_ref()
            .is_some_and(|p| !p.done() || !p.matches(&f.request))
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
pub(super) fn finish_pair(
    stage: &mut Connection,
    registry: &mut Connection,
    anchor: &AnchorState,
    v: &Verified,
) -> R<()> {
    validate_finish(stage, registry, anchor, v)?;
    // Either crash intermediate (one marker remains) still blocks intake.
    for (db, registry) in [(stage, false), (registry, true)] {
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        if state(&tx)?.is_some() {
            if tx
                .execute("DELETE FROM erase_control WHERE id=1", [])
                .map_err(unavailable)?
                != 1
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            bump(&tx, registry)?;
        }
        tx.commit().map_err(unavailable)?;
        checkpoint_secure(db)?;
    }
    Ok(())
}
fn enabled() -> bool {
    std::env::var("APP_V3_ERASURE_OPERATOR_ENABLED").as_deref() == Ok("1")
}
pub(crate) fn run_begin(root: &Path, case: &str, out: &Path) -> R<()> {
    if !enabled() || !out.is_absolute() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let op = hex::<16>(case).ok_or(StatusCode::BAD_REQUEST)?;
    let parent = gate::private_root(out.parent().ok_or(StatusCode::BAD_REQUEST)?)?;
    operator::require_owner_encryption(&parent)?;
    if out.exists() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let store = PilotStore::open(root)?;
    let _lease = store.acquire()?;
    store.maintenance_precheck()?;
    let now = crate::now_ms();
    let mut stage = local_open(&store.stage())?;
    let mut registry = local_open(&store.registry())?;
    let prior = reconcile_receipt(&store, &registry, &mut stage, now)?
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let req = EraseRequest {
        operation: hex_string(&op),
        store_id: hex_string(&prior.store),
        base_serial: prior.receipt.serial,
        base_digest: hex_string(&prior.digest),
    };
    start_pair(&mut stage, &mut registry, &req, now)?;
    operator::fresh_file(out, &serde_json::to_vec(&req).map_err(unavailable)?)?;
    operator::require_owner_encryption(out)?;
    println!(
        "{}",
        json!({"case_id":case,"state":"pending_independent_restore_hold"})
    );
    Ok(())
}
pub(crate) fn run_apply(root: &Path, permit: &Path) -> R<()> {
    if !enabled() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let store = PilotStore::open(root)?;
    let bytes = gate::capped_read(permit, gate::MAX_ANCHOR)?;
    let case = apply_verified(&store, &bytes, crate::now_ms())?;
    println!(
        "{}",
        json!({"case_id":case,"state":"redacted_hold_pending_clean_backup"})
    );
    Ok(())
}
pub(super) fn apply_verified(store: &PilotStore, bytes: &[u8], now: i64) -> R<String> {
    let _lease = store.acquire()?;
    store.maintenance_precheck()?;
    let (anchor, base) = store.verify_anchor_transport(bytes, now, false)?;
    let fence = anchor
        .erasure
        .as_ref()
        .filter(|f| f.held())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let base = base.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if !fence.request.matches_base(&base) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut stage = local_open(&store.stage())?;
    let mut registry = local_open(&store.registry())?;
    let previous = reconcile_receipt(store, &registry, &mut stage, now)?
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if previous.digest != base.digest {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let st = state(&stage)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let rg = state(&registry)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if !st.matches(&fence.request) || !rg.matches(&fence.request) || (rg.done() && !st.done()) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if !rg.done() {
        operator::purge_source_old(store, &fence.request)?;
    }
    apply_pair(&mut stage, &mut registry, &fence.request, now)?;
    store.postcheck()?;
    Ok(fence.request.operation.clone())
}

#[test]
fn only_confirmed_erase_scope_can_start_and_partial_start_never_admits() {
    let mut st = Connection::open_in_memory().unwrap();
    st.execute_batch(STAGE).unwrap();
    let mut rg = Connection::open_in_memory().unwrap();
    rg.execute_batch(ACTIVITY).unwrap();
    rg.execute(
        "INSERT INTO registry_control VALUES(1,randomblob(16),0)",
        [],
    )
    .unwrap();
    let day = 20818;
    let now = day * DAY + 100;
    activity(&mut rg, cred(1), day, true, false).unwrap();
    submit(
        &mut st,
        cred(1),
        packet(1, 1, day, "customs", Some(1)),
        day,
        &[],
    )
    .unwrap();
    let req = |op: String| EraseRequest {
        operation: op,
        store_id: "11".repeat(16),
        base_serial: 1,
        base_digest: "22".repeat(32),
    };
    for purpose in ["review", "correction", "revoke"] {
        let c = rights::verified_synthetic_case(&mut rg, purpose, cred(1), now).unwrap();
        assert_eq!(
            start_pair(&mut st, &mut rg, &req(c), now + 2),
            Err(StatusCode::GONE)
        );
        require_idle(&st, &rg).unwrap();
    }
    let raw = rights::unconfirmed_synthetic_case(&mut rg, "erase", now).unwrap();
    assert_eq!(
        start_pair(&mut st, &mut rg, &req(raw), now + 2),
        Err(StatusCode::GONE)
    );
    let case = rights::verified_synthetic_case(&mut rg, "erase", cred(1), now).unwrap();
    let req = req(case);
    // Simulate process loss after first registry transaction durably committed.
    let mut p = Pending::new(&req).unwrap();
    p.expected_facts = 1;
    let tx = rg.transaction().unwrap();
    marker(&tx, &p, true).unwrap();
    tx.commit().unwrap();
    assert!(require_idle(&st, &rg).is_err());
    assert!(snapshot_state(&st, &rg).is_err());
    start_pair(&mut st, &mut rg, &req, now + 2).unwrap();
    start_pair(&mut st, &mut rg, &req, now + 2).unwrap();
    assert!(require_idle(&st, &rg).is_err());
    assert_eq!(totals(&st).0, 1);
}

#[test]
fn overdue_linked_fact_lost_to_weekly_ttl_cannot_be_reported_erased() {
    let mut st = Connection::open_in_memory().unwrap();
    st.execute_batch(STAGE).unwrap();
    let mut rg = Connection::open_in_memory().unwrap();
    rg.execute_batch(ACTIVITY).unwrap();
    rg.execute(
        "INSERT INTO registry_control VALUES(1,randomblob(16),0)",
        [],
    )
    .unwrap();
    let sample = 20818_i64;
    let day = week_period(sample).first;
    let current = week_period(day).last + GRACE;
    let now = current * DAY + 100;
    activity(&mut rg, cred(1), current, true, false).unwrap();
    submit(
        &mut st,
        cred(1),
        packet(1, 1, day + 6, "customs", Some(1)),
        current,
        &[],
    )
    .unwrap();
    let op = rights::verified_synthetic_case(&mut rg, "erase", cred(1), now).unwrap();
    let req = EraseRequest {
        operation: op,
        store_id: "11".repeat(16),
        base_serial: 1,
        base_digest: "22".repeat(32),
    };
    start_pair(&mut st, &mut rg, &req, now + 2).unwrap();
    let p = state(&st).unwrap().unwrap();
    assert_eq!(p.expected_facts, 1);
    // Ordinary expiry is independent. A stalled request cannot retain raw
    // forever, and it also cannot turn an already lost mapping into success.
    finalize(&mut st, current + 1).unwrap();
    assert_eq!(
        rights::linked_counts(&st, &cred(1).id).unwrap(),
        rights::LinkedCounts::default()
    );
    assert_eq!(
        redact_stage(&mut st, &p, &cred(1).id),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert!(require_idle(&st, &rg).is_err());
    assert!(snapshot_state(&st, &rg).is_err());
    assert_eq!(totals(&st).0, 1);
}
