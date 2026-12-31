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
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EraseDisposition {
    Erased,
    CaseExpired,
    LinkageExpired,
}
impl EraseDisposition {
    pub(super) fn phase(self) -> i64 {
        match self {
            Self::Erased => 2,
            Self::CaseExpired => 3,
            Self::LinkageExpired => 4,
        }
    }
    pub(super) fn successful(self) -> bool {
        self == Self::Erased
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct EraseFence {
    pub request: EraseRequest,
    pub disposition: EraseDisposition,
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
    subject_commit: Option<[u8; 32]>,
    scope_evidence: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeEvidence {
    until_day: i64,
    weeks: std::collections::BTreeMap<i64, i64>,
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
            subject_commit: None,
            scope_evidence: None,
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
            && self.subject_commit == other.subject_commit
            && self.scope_evidence == other.scope_evidence
    }
    fn done(&self) -> bool {
        self.outcome().is_some()
    }
    pub(super) fn outcome(&self) -> Option<EraseDisposition> {
        match self.phase {
            2 => Some(EraseDisposition::Erased),
            3 => Some(EraseDisposition::CaseExpired),
            4 => Some(EraseDisposition::LinkageExpired),
            _ => None,
        }
    }
    fn bind_subject(&mut self, subject: &[u8; 16]) {
        let mut h = Sha256::new();
        h.update(b"tarkovstats-app/v3/pending-erase-subject/v1\0");
        h.update(self.operation);
        h.update(subject);
        self.subject_commit = Some(h.finalize().into());
    }
    fn subject_matches(&self, subject: &[u8; 16]) -> bool {
        let mut copy = self.clone();
        copy.bind_subject(subject);
        self.subject_commit == copy.subject_commit
    }
    fn scope(&self) -> R<ScopeEvidence> {
        let raw = self
            .scope_evidence
            .as_deref()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let s: ScopeEvidence = serde_json::from_str(raw).map_err(unavailable)?;
        if raw.len() > 256
            || !(0..=100_000).contains(&s.until_day)
            || s.weeks.len() > 4
            || s.weeks
                .iter()
                .any(|(&w, &n)| !(0..=100_000).contains(&w) || week_period(w).first != w || n <= 0)
            || s.weeks.values().try_fold(0i64, |a, b| a.checked_add(*b))
                != Some(self.expected_facts)
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(s)
    }
    fn set_scope(&mut self, created: i64, counts: &rights::LinkedCounts) -> R<()> {
        self.expected_facts = counts
            .staged
            .checked_add(counts.weekly)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        self.scope_evidence = Some(
            serde_json::to_string(&ScopeEvidence {
                until_day: created.div_euclid(DAY) + rights::CASE_DAYS,
                weeks: counts.weeks.clone(),
            })
            .map_err(unavailable)?,
        );
        self.scope()?;
        Ok(())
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
            "SELECT phase,operation,base_serial,base_digest,expected_facts,subject_commit,scope_evidence FROM erase_control WHERE id=1",
            [],
            |r| {
                Ok(Pending {
                    phase: r.get(0)?,
                    operation: r.get(1)?,
                    base_serial: r.get(2)?,
                    base_digest: r.get(3)?,
                    expected_facts:r.get(4)?,
                    subject_commit:r.get(5)?,
                    scope_evidence:r.get(6)?,
                })
            },
        )
        .optional()
        .map_err(unavailable)?;
    if v.as_ref().is_some_and(|p| {
        !matches!(p.phase, 1..=4)
            || !(1..100000).contains(&p.base_serial)
            || p.expected_facts < 0
            || (p.done()
                && (p.expected_facts != 0
                    || p.subject_commit.is_some()
                    || p.scope_evidence.is_some()))
            || (!p.done()
                && (p.scope().is_err() || (p.subject_commit.is_none() && p.expected_facts != 0)))
    }) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(v)
}
/// Independent bounded privacy housekeeping: after the original verified proof
/// window, retain only the opaque operation/base/deadline. The hold stays active
/// and can never authorize erasure; case failure still needs an independent
/// signed disposition and a fresh verified pair. Corrupt scope metadata is
/// scrubbed to a deliberately invalid hold, never accepted as natural expiry.
pub(super) fn expire_pending(db: &Connection, today: i64, registry: bool) -> R<()> {
    db.pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let tx = db.unchecked_transaction().map_err(unavailable)?;
    let (reduced, invalid) = match state(&tx) {
        Ok(Some(p)) if !p.done() && p.subject_commit.is_some() && today > p.scope()?.until_day => {
            let scope = ScopeEvidence {
                until_day: p.scope()?.until_day,
                weeks: Default::default(),
            };
            (
                Some(serde_json::to_string(&scope).map_err(unavailable)?),
                false,
            )
        }
        Ok(_) => (None, false),
        Err(_) => (Some(r#"{"until_day":-1,"weeks":{}}"#.to_owned()), true),
    };
    if let Some(reduced) = reduced {
        let n=tx.execute("UPDATE erase_control SET expected_facts=0,subject_commit=NULL,scope_evidence=?1 WHERE id=1 AND phase=1 AND (subject_commit IS NOT NULL OR expected_facts<>0 OR scope_evidence<>?1)",[reduced]).map_err(unavailable)?;
        if n > 0 {
            bump(&tx, registry)?;
        }
    }
    tx.commit().map_err(unavailable)?;
    checkpoint_secure(db)?;
    if invalid {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    } else {
        Ok(())
    }
}
fn expire_pair_pending(stage: &Connection, registry: &Connection, today: i64) -> R<()> {
    let st = expire_pending(stage, today, false);
    let rg = expire_pending(registry, today, true);
    st?;
    rg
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
        (Some(a), Some(b))
            if a.done() && b.done() && a.outcome() == b.outcome() && a.same_operation(&b) =>
        {
            Ok(Some(a))
        }
        _ => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}
fn marker(tx: &Transaction<'_>, p: &Pending, registry: bool) -> R<()> {
    tx.execute(
        "INSERT INTO erase_control VALUES(1,1,?1,?2,?3,?4,?5,?6)",
        params![
            p.operation.as_slice(),
            p.base_serial,
            p.base_digest.as_slice(),
            p.expected_facts,
            p.subject_commit.as_ref().map(|x| x.as_slice()),
            p.scope_evidence.as_deref()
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
fn phase_done(
    tx: &Transaction<'_>,
    p: &Pending,
    registry: bool,
    outcome: EraseDisposition,
) -> R<()> {
    if tx.execute("UPDATE erase_control SET phase=?5,expected_facts=0,subject_commit=NULL,scope_evidence=NULL WHERE id=1 AND phase=1 AND operation=?1 AND base_serial=?2 AND base_digest=?3 AND expected_facts=?4 AND subject_commit=?6 AND scope_evidence=?7",params![p.operation.as_slice(),p.base_serial,p.base_digest.as_slice(),p.expected_facts,outcome.phase(),p.subject_commit.as_ref().map(|x|x.as_slice()),p.scope_evidence.as_deref()]).map_err(unavailable)?!=1{
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    bump(tx, registry)
}
fn mark_indeterminate(
    db: &mut Connection,
    p: &Pending,
    registry: bool,
    outcome: EraseDisposition,
) -> R<()> {
    if outcome.successful()
        || (p.outcome() == Some(EraseDisposition::CaseExpired)
            && outcome != EraseDisposition::CaseExpired)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    if state(&tx)?.as_ref() != Some(p) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if p.outcome() != Some(outcome) {
        if tx.execute("UPDATE erase_control SET phase=?2,expected_facts=0,subject_commit=NULL,scope_evidence=NULL WHERE id=1 AND operation=?1",params![p.operation.as_slice(),outcome.phase()]).map_err(unavailable)?!=1{
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        bump(&tx, registry)?;
    }
    tx.commit().map_err(unavailable)?;
    checkpoint_secure(db)
}
type VerifiedCaseRow = (i64, i64, Option<i64>, Option<[u8; 16]>);
fn verify_case(registry: &Connection, p: &Pending, now: i64) -> R<([u8; 16], i64)> {
    let scope = if p.scope_evidence.is_some() {
        Some(p.scope()?)
    } else {
        None
    };
    let today = now.div_euclid(DAY);
    if let Some(s) = scope.as_ref().filter(|_| p.subject_commit.is_none()) {
        return Err(if today > s.until_day {
            StatusCode::GONE
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        });
    }
    let absent = if scope.as_ref().is_some_and(|s| today <= s.until_day) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::GONE
    };
    let row:Option<VerifiedCaseRow>=registry.query_row("SELECT created_ms,challenge_expires_ms,confirmed_ms,credential_id FROM privacy_cases WHERE case_id=?1 AND purpose='erase'",[p.operation.as_slice()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(unavailable)?;
    let Some((created, expires, Some(confirmed), Some(subject))) = row else {
        return Err(absent);
    };
    if p.subject_commit.is_some() && !p.subject_matches(&subject) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let until = created
        .div_euclid(DAY)
        .checked_add(rights::CASE_DAYS)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if created < 0
        || created.checked_add(DAY) != Some(expires)
        || confirmed < created
        || confirmed > expires
        || now < confirmed
        || scope.as_ref().is_some_and(|s| s.until_day != until)
    {
        return Err(if scope.is_some() {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::GONE
        });
    }
    if today > until {
        return Err(StatusCode::GONE);
    }
    if created <= rights::privacy_floor(registry)? {
        return Err(absent);
    }
    let valid:bool=registry.query_row("SELECT EXISTS(SELECT 1 FROM registrations WHERE credential_id=?1 AND length(hash)=32 AND coalesce(last_active,first_day) BETWEEN ?2 AND ?3)",params![subject.as_slice(),today-90,today],|r|r.get(0)).map_err(unavailable)?;
    if !valid {
        return Err(absent);
    }
    Ok((subject, created))
}
// The original valid proof and linked count were durably captured already.
// A crash before writing the opaque request file must not create an unresolvable
// hold when the proof expires. Reissue only that same operation/commitment;
// actual redaction still requires a valid fresh check or a signed failure.
fn resume_start(registry: &Connection, p: &Pending, now: i64) -> R<()> {
    match verify_case(registry, p, now) {
        Ok(_) | Err(StatusCode::GONE) => Ok(()),
        Err(e) => Err(e),
    }
}
pub(super) fn start_pair(
    stage: &mut Connection,
    registry: &mut Connection,
    req: &EraseRequest,
    now: i64,
) -> R<()> {
    let mut p = Pending::new(req)?;
    expire_pair_pending(stage, registry, now.div_euclid(DAY))?;
    require_retention_safe(stage)?;
    if pending_archive(stage)?.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Registry first: crash between the two transactions still blocks all
    // writes. Never replace the originally verified linked-fact count on
    // resume; otherwise normal TTL could silently hide an unfulfilled request.
    match (state(stage)?, state(registry)?) {
        (None, None) => {
            let (subject, created) = verify_case(registry, &p, now)?;
            let counts = rights::linked_counts(stage, &subject)?;
            p.bind_subject(&subject);
            p.set_scope(created, &counts)?;
            let tx = registry
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(unavailable)?;
            marker(&tx, &p, true)?;
            tx.commit().map_err(unavailable)?;
        }
        (None, Some(b)) if !b.done() && b.matches(req) => {
            resume_start(registry, &b, now)?;
            p = b;
        }
        (Some(a), Some(b)) if !a.done() && !b.done() && a.matches(req) && a == b => {
            resume_start(registry, &b, now)?;
            return Ok(());
        }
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
fn verify_linkage(
    stage: &Connection,
    p: &Pending,
    counts: &rights::LinkedCounts,
    now: i64,
    outcome: EraseDisposition,
) -> R<()> {
    let scope = p.scope()?;
    if counts.weeks.keys().any(|w| !scope.weeks.contains_key(w)) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut lost = false;
    for (&first, &expected) in &scope.weeks {
        let actual = counts.weeks.get(&first).copied().unwrap_or(0);
        if actual == expected {
            continue;
        }
        let wp = week_period(first);
        if outcome != EraseDisposition::LinkageExpired
            || actual != 0
            || now.div_euclid(DAY) <= wp.last + GRACE
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let row:Option<(i64,i64,[u8;32])>=stage.query_row("SELECT closed_on,facts,evidence FROM closed_periods WHERE kind='week' AND first_day=?1 AND last_day=?2",params![wp.first,wp.last],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(unavailable)?;
        let Some((closed, facts, digest)) = row else {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        };
        let total: i64 = stage
            .query_row(
                "SELECT coalesce(sum(raids),0) FROM daily_totals WHERE day BETWEEN ?1 AND ?2",
                params![wp.first, wp.last],
                |r| r.get(0),
            )
            .map_err(unavailable)?;
        let still_key:bool=stage.query_row("SELECT EXISTS(SELECT 1 FROM period_keys WHERE kind='week' AND first_day=?1 AND last_day=?2)",params![wp.first,wp.last],|r|r.get(0)).map_err(unavailable)?;
        if closed <= wp.last + GRACE
            || closed > now.div_euclid(DAY)
            || facts < expected
            || facts != total
            || still_key
            || period_evidence_digest(stage, &wp)? != digest
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        lost = true;
    }
    if (outcome == EraseDisposition::LinkageExpired) != lost
        || outcome == EraseDisposition::CaseExpired
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
pub(super) fn redact_stage(
    stage: &mut Connection,
    p: &Pending,
    subject: &[u8; 16],
    now: i64,
    outcome: EraseDisposition,
) -> R<()> {
    require_retention_safe(stage)?;
    if pending_archive(stage)?.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let old = rights::linked_counts(stage, subject)?;
    // A linked day can move to weekly carry while intake is held. But if it
    // became impossible to identify a previously linked fact (weekly TTL or
    // corruption), cannot honestly certify it was erased: stay held, no archive.
    if !p.subject_matches(subject) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    verify_linkage(stage, p, &old, now, outcome)?;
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
                    *removed
                        .weeks
                        .entry(week_period(period.first).first)
                        .or_default() += n;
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
                if n > 0 {
                    *removed.weeks.entry(period.first).or_default() += n;
                }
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
    phase_done(&tx, p, false, outcome)?;
    tx.commit().map_err(unavailable)?;
    checkpoint_secure(stage)?;
    if rights::linked_counts(stage, subject)? != rights::LinkedCounts::default() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn redact_registry(
    registry: &mut Connection,
    p: &Pending,
    subject: &[u8; 16],
    now: i64,
    outcome: EraseDisposition,
) -> R<()> {
    if outcome == EraseDisposition::CaseExpired {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    registry
        .pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let tx = registry
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    if state(&tx)?.as_ref() != Some(p) || verify_case(&tx, p, now)?.0 != *subject {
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
    phase_done(&tx, p, true, outcome)?;
    tx.commit().map_err(unavailable)?;
    checkpoint_secure(registry)
}
fn preflight_apply(
    stage: &Connection,
    registry: &Connection,
    req: &EraseRequest,
    now: i64,
    outcome: EraseDisposition,
) -> R<(Pending, Pending)> {
    require_retention_safe(stage)?;
    if pending_archive(stage)?.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let a = state(stage)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let b = state(registry)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if !a.matches(req)
        || !b.matches(req)
        || (b.done() && !a.done())
        || (!a.done() && !a.same_operation(&b))
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if a.outcome() == Some(outcome) && b.outcome() == Some(outcome) {
        return Ok((a, b));
    }
    if b.done() {
        // Both prior transactions already finished. A newly signed conservative
        // disposition can only downgrade the exact operation, never create a
        // new mutation or certify success from a failed result.
        if outcome.successful()
            || (a.outcome() == Some(EraseDisposition::CaseExpired)
                || b.outcome() == Some(EraseDisposition::CaseExpired))
                && outcome != EraseDisposition::CaseExpired
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        return Ok((a, b));
    }
    if outcome == EraseDisposition::CaseExpired {
        if verify_case(registry, &b, now) != Err(StatusCode::GONE) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else {
        let (subject, _) = verify_case(registry, &b, now)?;
        let counts = rights::linked_counts(stage, &subject)?;
        if !a.done() {
            if !a.subject_matches(&subject) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            verify_linkage(stage, &a, &counts, now, outcome)?;
        } else if (a.outcome() != Some(outcome)
            && (outcome.successful() || a.outcome() != Some(EraseDisposition::Erased)))
            || counts != rights::LinkedCounts::default()
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ok((a, b))
}
fn apply_pair(
    stage: &mut Connection,
    registry: &mut Connection,
    req: &EraseRequest,
    now: i64,
    outcome: EraseDisposition,
) -> R<()> {
    expire_pair_pending(stage, registry, now.div_euclid(DAY))?;
    let (a, b) = preflight_apply(stage, registry, req, now, outcome)?;
    if a.outcome() == Some(outcome) && b.outcome() == Some(outcome) {
        checkpoint_secure(stage)?;
        checkpoint_secure(registry)?;
        return Ok(());
    }
    if b.done() || outcome == EraseDisposition::CaseExpired {
        // Signed terminal downgrade or explicitly expired proof. No new mutation of linked facts.
        // Explicit owner-signed failure disposition. No additional target data
        // changes when the original verified binding is no longer available.
        mark_indeterminate(stage, &a, false, outcome)?;
        mark_indeterminate(registry, &b, true, outcome)?;
        return Ok(());
    }
    let (subject, _) = verify_case(registry, &b, now)?;
    if !a.done() {
        redact_stage(stage, &a, &subject, now, outcome)?;
    } else if a.outcome() != Some(outcome) {
        mark_indeterminate(stage, &a, false, outcome)?;
    }
    checkpoint_secure(stage)?;
    redact_registry(registry, &b, &subject, now, outcome)?;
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
            .is_some_and(|p| p.outcome() != Some(f.disposition) || !p.matches(&f.request))
        || b.as_ref()
            .is_some_and(|p| p.outcome() != Some(f.disposition) || !p.matches(&f.request))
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
    let (case, outcome) = apply_verified(&store, &bytes, crate::now_ms())?;
    println!(
        "{}",
        json!({"case_id":case,"state":if outcome.successful(){"redacted_hold_pending_clean_backup"}else{"indeterminate_hold_pending_clean_backup"},"disposition":outcome})
    );
    Ok(())
}
pub(super) fn apply_verified(
    store: &PilotStore,
    bytes: &[u8],
    now: i64,
) -> R<(String, EraseDisposition)> {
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
    expire_pair_pending(&stage, &registry, now.div_euclid(DAY))?;
    let previous = reconcile_receipt(store, &registry, &mut stage, now)?
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if previous.digest != base.digest {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Validate the originally verified subject commitment before any source
    // raw-copy cleanup, not only before modifying the stage database.
    let (st, rg) = preflight_apply(&stage, &registry, &fence.request, now, fence.disposition)?;
    // A changed signed result also invalidates any already exported prior
    // terminal bundle; never delete a fresh exact matching retry bundle.
    if st.outcome() != Some(fence.disposition) || rg.outcome() != Some(fence.disposition) {
        operator::purge_source_old(store, &fence.request)?;
    }
    apply_pair(
        &mut stage,
        &mut registry,
        &fence.request,
        now,
        fence.disposition,
    )?;
    store.postcheck()?;
    Ok((fence.request.operation.clone(), fence.disposition))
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
    p.bind_subject(&cred(1).id);
    p.set_scope(now, &rights::linked_counts(&st, &cred(1).id).unwrap())
        .unwrap();
    let tx = rg.transaction().unwrap();
    marker(&tx, &p, true).unwrap();
    tx.commit().unwrap();
    assert!(require_idle(&st, &rg).is_err());
    assert!(snapshot_state(&st, &rg).is_err());
    // The operator lost the request file and the original proof expired
    // before recovering the partial start. Only recreate the identical hold.
    let later = now + 8 * DAY;
    start_pair(&mut st, &mut rg, &req, later).unwrap();
    start_pair(&mut st, &mut rg, &req, later).unwrap();
    let after = state(&st).unwrap().unwrap();
    assert!(after.matches(&req));
    assert_eq!(state(&rg).unwrap(), Some(after.clone()));
    assert!(after.subject_commit.is_none());
    assert_eq!(after.expected_facts, 0);
    assert_eq!(
        after.scope().unwrap().until_day,
        p.scope().unwrap().until_day
    );
    assert!(require_idle(&st, &rg).is_err());
    assert_eq!(totals(&st).0, 1);
    assert!(apply_pair(&mut st, &mut rg, &req, later, EraseDisposition::Erased).is_err());
    apply_pair(&mut st, &mut rg, &req, later, EraseDisposition::CaseExpired).unwrap();
    assert_eq!(totals(&st).0, 1);
    assert_eq!(
        snapshot_state(&st, &rg).unwrap().unwrap().outcome(),
        Some(EraseDisposition::CaseExpired)
    );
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
    // Losing an individual staged row while its week is open is corruption,
    // not evidence of ordinary week expiry.
    assert_eq!(
        verify_linkage(
            &st,
            &p,
            &rights::LinkedCounts::default(),
            now,
            EraseDisposition::LinkageExpired
        ),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    finalize(&mut st, current + 1).unwrap();
    assert_eq!(
        rights::linked_counts(&st, &cred(1).id).unwrap(),
        rights::LinkedCounts::default()
    );
    assert_eq!(
        redact_stage(
            &mut st,
            &p,
            &cred(1).id,
            now + DAY + 2,
            EraseDisposition::Erased
        ),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert!(require_idle(&st, &rg).is_err());
    assert!(snapshot_state(&st, &rg).is_err());
    assert_eq!(totals(&st).0, 1);
    let tx = st.transaction().unwrap();
    tx.execute(
        "UPDATE closed_periods SET facts=facts+1 WHERE kind='week'",
        [],
    )
    .unwrap();
    assert_eq!(
        verify_linkage(
            &tx,
            &p,
            &rights::LinkedCounts::default(),
            now + DAY + 2,
            EraseDisposition::LinkageExpired
        ),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    tx.rollback().unwrap();
    // When an independently signed owner disposition is available, the
    // missing linkage can only resolve as indeterminate, never erased.
    apply_pair(
        &mut st,
        &mut rg,
        &req,
        now + DAY + 2,
        EraseDisposition::LinkageExpired,
    )
    .unwrap();
    let terminal = snapshot_state(&st, &rg).unwrap().unwrap();
    assert_eq!(terminal.outcome(), Some(EraseDisposition::LinkageExpired));
    assert_eq!(terminal.expected_facts, 0);
    assert!(terminal.subject_commit.is_none());
    assert!(terminal.scope_evidence.is_none());
    assert_eq!(totals(&st).0, 1); // unlinked candidate preserved; no individual guess
    assert_eq!(verify_registry(&rg, cred(1)), Err(StatusCode::UNAUTHORIZED));
}

#[test]
fn rebound_equal_count_case_refuses_before_mutation() {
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
    for i in 1..=2 {
        activity(&mut rg, cred(i), day, true, false).unwrap();
        submit(
            &mut st,
            cred(i),
            packet(i, 1, day, "customs", Some(1)),
            day,
            &[],
        )
        .unwrap();
    }
    let op = rights::verified_synthetic_case(&mut rg, "erase", cred(1), now).unwrap();
    let req = EraseRequest {
        operation: op,
        store_id: "11".repeat(16),
        base_serial: 1,
        base_digest: "22".repeat(32),
    };
    start_pair(&mut st, &mut rg, &req, now + 2).unwrap();
    let original = state(&rg).unwrap().unwrap();
    assert!(original.subject_matches(&cred(1).id) && !original.subject_matches(&cred(2).id));
    rg.execute(
        "UPDATE privacy_cases SET credential_id=?1",
        [cred(2).id.as_slice()],
    )
    .unwrap();
    for outcome in [
        EraseDisposition::Erased,
        EraseDisposition::CaseExpired,
        EraseDisposition::LinkageExpired,
    ] {
        assert_eq!(
            apply_pair(&mut st, &mut rg, &req, now + 3, outcome),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
    }
    assert_eq!(totals(&st).0, 2);
    assert!(verify_registry(&rg, cred(1)).is_ok() && verify_registry(&rg, cred(2)).is_ok());
    assert_eq!(state(&rg).unwrap().unwrap(), original);
}
#[test]
fn case_expiry_terminal_keeps_current_data_but_never_claims_erased() {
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
    let op = rights::verified_synthetic_case(&mut rg, "erase", cred(1), now).unwrap();
    let req = EraseRequest {
        operation: op,
        store_id: "11".repeat(16),
        base_serial: 1,
        base_digest: "22".repeat(32),
    };
    start_pair(&mut st, &mut rg, &req, now + 2).unwrap();
    assert_eq!(
        apply_pair(
            &mut st,
            &mut rg,
            &req,
            now + 3,
            EraseDisposition::CaseExpired
        ),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    // A corrupted/prematurely missing proof cannot masquerade as natural expiry.
    let op = hex::<16>(&req.operation).unwrap();
    let tx = rg.transaction().unwrap();
    tx.execute(
        "UPDATE privacy_cases SET confirmed_ms=created_ms-1 WHERE case_id=?1",
        [op.as_slice()],
    )
    .unwrap();
    assert_eq!(
        verify_case(&tx, &state(&st).unwrap().unwrap(), now + 3),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    tx.rollback().unwrap();
    let tx = rg.transaction().unwrap();
    tx.execute(
        "DELETE FROM privacy_cases WHERE case_id=?1",
        [op.as_slice()],
    )
    .unwrap();
    assert_eq!(
        verify_case(&tx, &state(&st).unwrap().unwrap(), now + 3),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    tx.rollback().unwrap();
    retention_pass(&mut st, &rg, day + 7).unwrap();
    assert!(state(&st).unwrap().unwrap().subject_commit.is_some());
    assert!(state(&rg).unwrap().unwrap().subject_commit.is_some());
    // Independently scheduled halves, as if interrupted between databases.
    retention_stage(&mut st, day + 8).unwrap();
    let scrubbed = state(&st).unwrap().unwrap();
    assert!(
        scrubbed.subject_commit.is_none()
            && scrubbed.expected_facts == 0
            && scrubbed.scope().unwrap().weeks.is_empty()
    );
    assert!(require_idle(&st, &rg).is_err());
    assert!(snapshot_state(&st, &rg).is_err());
    expire_inactive(&rg, day + 8).unwrap();
    assert_eq!(state(&rg).unwrap(), Some(scrubbed));
    assert_eq!(
        apply_pair(
            &mut st,
            &mut rg,
            &req,
            now + 8 * DAY,
            EraseDisposition::Erased
        ),
        Err(StatusCode::GONE)
    );
    apply_pair(
        &mut st,
        &mut rg,
        &req,
        now + 8 * DAY,
        EraseDisposition::CaseExpired,
    )
    .unwrap();
    apply_pair(
        &mut st,
        &mut rg,
        &req,
        now + 8 * DAY + 1,
        EraseDisposition::CaseExpired,
    )
    .unwrap();
    assert_eq!(
        snapshot_state(&st, &rg).unwrap().unwrap().outcome(),
        Some(EraseDisposition::CaseExpired)
    );
    assert_eq!(totals(&st).0, 1);
    assert!(verify_registry(&rg, cred(1)).is_ok());
    assert!(state(&rg).unwrap().unwrap().subject_commit.is_none());
}
#[test]
fn corrupt_pending_scope_is_scrubbed_but_never_reclassified_as_verified_expiry() {
    let mut st = Connection::open_in_memory().unwrap();
    let mut rg = Connection::open_in_memory().unwrap();
    st.execute_batch(STAGE).unwrap();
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
    let req = EraseRequest {
        operation: rights::verified_synthetic_case(&mut rg, "erase", cred(1), now).unwrap(),
        store_id: "11".repeat(16),
        base_serial: 1,
        base_digest: "22".repeat(32),
    };
    start_pair(&mut st, &mut rg, &req, now + 2).unwrap();
    rg.execute(
        "UPDATE erase_control SET scope_evidence='bad-json' WHERE id=1",
        [],
    )
    .unwrap();
    assert!(retention_pass(&mut st, &rg, day + 8).is_err());
    for db in [&st, &rg] {
        let fields: (i64, bool) = db
            .query_row(
                "SELECT expected_facts,subject_commit IS NULL FROM erase_control",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(fields, (0, true));
    }
    assert!(state(&rg).is_err() && require_idle(&st, &rg).is_err());
    assert!(
        apply_pair(
            &mut st,
            &mut rg,
            &req,
            now + 8 * DAY,
            EraseDisposition::CaseExpired
        )
        .is_err()
    );
    assert_eq!(totals(&st).0, 1);
}
#[test]
fn inconsistent_retired_registration_never_admits_a_raid() {
    let mut st = Connection::open_in_memory().unwrap();
    st.execute_batch(STAGE).unwrap();
    let mut rg = Connection::open_in_memory().unwrap();
    rg.execute_batch(ACTIVITY).unwrap();
    let day = 20818;
    activity(&mut rg, cred(1), day, true, false).unwrap();
    rg.execute(
        "INSERT INTO erased_credentials VALUES(?1,?2)",
        params![retired_tag(&cred(1).id).as_slice(), day + GRACE],
    )
    .unwrap();
    assert_eq!(
        ingest_raids(
            &mut rg,
            &mut st,
            cred(1),
            packet(1, 1, day, "customs", Some(1)),
            day,
            &[],
            QuotaPolicy::maximum()
        ),
        Err(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(totals(&st).0, 0);
    assert_eq!(receipt_counts(&st, day), (0, 0, 0));
}
