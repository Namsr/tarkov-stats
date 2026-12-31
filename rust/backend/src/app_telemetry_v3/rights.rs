//! Private-contact verification for temporary pseudonymous contributions.
//! No public export, automatic erasure, account creation or telemetry read path.
use super::*;

const CHALLENGE_MS: i64 = DAY;
pub(super) const CASE_DAYS: i64 = 7;
const CASE_LIMIT: i64 = 128;
const CASE_DOMAIN: &[u8] = b"TarkovStats-APP-v3-private-contact-case-v1\0";
type ProofCaseRow = ([u8; 16], i64, i64, Option<Vec<u8>>);
type StatusCaseRow = (String, i64, i64, Option<i64>, Option<[u8; 16]>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirm {
    version: u32,
    case: String,
    purpose: String,
}
fn purpose(s: &str) -> R<&str> {
    if matches!(s, "review" | "correction" | "revoke" | "erase") {
        Ok(s)
    } else {
        Err(StatusCode::BAD_REQUEST)
    }
}
fn challenge_digest(code: [u8; 32], purpose: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(CASE_DOMAIN);
    hash.update(purpose.as_bytes());
    hash.update([0]);
    hash.update(code);
    hash.finalize().into()
}
#[derive(Serialize)]
struct Issued {
    case_id: String,
    challenge: String,
    purpose: String,
    challenge_expires_ms: i64,
}
pub(super) fn privacy_floor(registry: &Connection) -> R<i64> {
    let floor: i64 = registry
        .query_row(
            "SELECT invalid_through_ms FROM privacy_guard WHERE id=1",
            [],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    if floor < -1 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(floor)
}
fn issue(registry: &mut Connection, scope: &str, now: i64) -> R<Issued> {
    purpose(scope)?;
    if now < 0 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let until = now
        .checked_add(CHALLENGE_MS)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let tx = registry
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    pilot_registry_state(&tx)?;
    if now <= privacy_floor(&tx)? {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let count: i64 = tx
        .query_row("SELECT count(*) FROM privacy_cases", [], |r| r.get(0))
        .map_err(unavailable)?;
    if count >= CASE_LIMIT {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let random = SystemRandom::new();
    let mut id = [0u8; 16];
    let mut code = [0u8; 32];
    random.fill(&mut id).map_err(unavailable)?;
    random.fill(&mut code).map_err(unavailable)?;
    let digest = challenge_digest(code, scope);
    tx.execute(
        "INSERT INTO privacy_cases VALUES(?1,?2,?3,?4,?5,NULL,NULL)",
        params![id.as_slice(), digest.as_slice(), scope, now, until],
    )
    .map_err(unavailable)?;
    tx.execute("UPDATE registry_control SET seq=seq+1 WHERE id=1", [])
        .map_err(unavailable)?;
    tx.commit().map_err(unavailable)?;
    Ok(Issued {
        case_id: hex_string(&id),
        challenge: hex_string(&code),
        purpose: scope.to_owned(),
        challenge_expires_ms: until,
    })
}
#[allow(deprecated)]
fn prove(registry: &mut Connection, c: Credential, request: Confirm, now: i64) -> R<()> {
    if request.version != 3 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let purpose = purpose(&request.purpose)?;
    let code = hex::<32>(&request.case).ok_or(StatusCode::BAD_REQUEST)?;
    let digest = challenge_digest(code, purpose);
    let tx = registry
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    pilot_registry_state(&tx)?;
    // Verify only a pre-existing, still-retained installation credential.
    // This is not registration, activity, a raid submission or consent.
    let old: Option<(Vec<u8>, i64)> = tx
        .query_row(
            "SELECT hash,coalesce(last_active,first_day) FROM registrations WHERE credential_id=?1",
            [c.id.as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(unavailable)?;
    let Some((hash, last)) = old else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let today = now.div_euclid(DAY);
    if erase::credential_retired(&tx, &c.id, today)?
        || last > today
        || last < today - 90
        || hash.len() != 32
        || ring::constant_time::verify_slices_are_equal(&hash, &c.hash).is_err()
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let row:Option<ProofCaseRow>=tx.query_row("SELECT case_id,created_ms,challenge_expires_ms,credential_id FROM privacy_cases WHERE challenge_hash=?1 AND purpose=?2",params![digest.as_slice(),purpose],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(unavailable)?;
    let Some((id, created, expires, bound)) = row else {
        return Err(StatusCode::GONE);
    };
    if created <= privacy_floor(&tx)?
        || now < created
        || now > expires
        || created.checked_add(CHALLENGE_MS) != Some(expires)
    {
        return Err(StatusCode::GONE);
    }
    if let Some(owner) = bound {
        // Same proved credential and the same exact challenge may recover a lost
        // response, never extend the deadline or bind another installation.
        if ring::constant_time::verify_slices_are_equal(&owner, &c.id).is_err() {
            return Err(StatusCode::GONE);
        }
        return Ok(());
    }
    if tx.execute("UPDATE privacy_cases SET credential_id=?1,confirmed_ms=?2 WHERE case_id=?3 AND credential_id IS NULL",params![c.id.as_slice(),now,id.as_slice()]).map_err(unavailable)?!=1{return Err(StatusCode::SERVICE_UNAVAILABLE)}
    tx.execute("UPDATE registry_control SET seq=seq+1 WHERE id=1", [])
        .map_err(unavailable)?;
    tx.commit().map_err(unavailable)
}
pub(super) fn expire_cases(tx: &Transaction<'_>, today: i64) -> R<usize> {
    // Challenge validity uses exact milliseconds. Physical housekeeping uses
    // UTC days: unconfirmed cases at most ~2 days and confirmed case mapping
    // at most ~8 days from issuance, never extended by replay.
    let day_start = today
        .checked_mul(DAY)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let retained_start = (today - CASE_DAYS)
        .checked_mul(DAY)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    tx.execute("DELETE FROM privacy_cases WHERE (credential_id IS NULL AND challenge_expires_ms<?1) OR created_ms<?2",params![day_start,retained_start]).map_err(unavailable)
}
pub(super) async fn local_confirm(
    State(a): State<LocalHttp>,
    Extension(c): Extension<Credential>,
    Json(body): Json<Confirm>,
) -> Response {
    let Ok(Ok(permit)) =
        tokio::time::timeout(Duration::from_secs(2), a.gate.clone().acquire_owned()).await
    else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [("cache-control", "no-store")],
        )
            .into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let _lease = match &a.store {
            Some(s) => Some(s.acquire()?),
            None => {
                #[cfg(not(test))]
                return Err(StatusCode::SERVICE_UNAVAILABLE);
                #[cfg(test)]
                None
            }
        };
        let mut registry = local_open(&a.registry)?;
        if let Some(s) = &a.store {
            s.privacy_precheck()?;
            let stage = local_open(&a.aggregate)?;
            s.identity(&registry, &stage)?;
            erase::require_idle(&stage, &registry)?;
        } else if erase::state(&registry)?.is_some() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        prove(&mut registry, c, body, crate::now_ms())
    })
    .await;
    let code = match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        Ok(Err(e)) => e,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    (code, [("cache-control", "no-store")]).into_response()
}

/// The case code is generated into a new private file, never printed in a public log.
/// No production use is authorized by this source. Operator must privately deliver
/// only the one-time challenge and purpose through the verified contact channel.
pub(crate) fn run_privacy_issue(root: &Path, scope: &str, out: &Path) -> R<()> {
    if !super::super::gate::privacy_enabled()
        || !out.is_absolute()
        || out.exists()
        || out.file_name().is_none()
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let parent = super::super::gate::private_root(out.parent().ok_or(StatusCode::BAD_REQUEST)?)?;
    operator::require_owner_encryption(&parent)?;
    let store = super::super::gate::PilotStore::open(root)?;
    let _lease = store.acquire()?;
    store.privacy_precheck()?;
    let mut rg = local_open(&store.registry())?;
    let st = local_open(&store.stage())?;
    store.identity(&rg, &st)?;
    erase::require_idle(&st, &rg)?;
    let issued = issue(&mut rg, scope, crate::now_ms())?;
    operator::fresh_file(out, &serde_json::to_vec(&issued).map_err(unavailable)?)?;
    operator::require_owner_encryption(out)?;
    // Do not write challenge, installation reference, bearer or hash to stdout.
    println!(
        "{}",
        json!({"case_id":issued.case_id,"challenge_expires_ms":issued.challenge_expires_ms,"purpose":issued.purpose})
    );
    Ok(())
}
#[derive(Debug, Serialize, Default, PartialEq, Eq)]
pub(super) struct LinkedCounts {
    pub staged: i64,
    pub weekly: i64,
    pub receipt_days: i64,
    #[serde(skip)]
    pub weeks: std::collections::BTreeMap<i64, i64>,
}
pub(super) fn saved_slot(key: &[u8; 32], id: &[u8; 16]) -> [u8; 32] {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), id)
        .as_ref()
        .try_into()
        .unwrap()
}
/// Read-only subject scope inspection. Never call cohort_slot (which may mint
/// keys), and never reconstruct a subject after its period key has expired.
#[allow(deprecated)]
pub(super) fn linked_counts(stage: &Connection, id: &[u8; 16]) -> R<LinkedCounts> {
    let tx = stage.unchecked_transaction().map_err(unavailable)?;
    let missing:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM staged_events d WHERE NOT EXISTS(SELECT 1 FROM period_keys k WHERE k.kind='day' AND k.first_day=d.day AND k.last_day=d.day) OR NOT EXISTS(SELECT 1 FROM period_keys k WHERE k.kind='week' AND k.first_day=d.day-((d.day+3)%7))) OR EXISTS(SELECT 1 FROM week_pending d WHERE NOT EXISTS(SELECT 1 FROM period_keys k WHERE k.kind='week' AND k.first_day=d.day-((d.day+3)%7))) OR EXISTS(SELECT 1 FROM receipt_quota q WHERE NOT EXISTS(SELECT 1 FROM period_keys k WHERE k.kind='quota' AND k.first_day=q.day AND k.last_day=q.day))",[],|r|r.get(0)).map_err(unavailable)?;
    if missing {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let periods = {
        let mut q = tx
            .prepare("SELECT kind,first_day,last_day FROM period_keys")
            .map_err(unavailable)?;
        q.query_map([], |r| {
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
    let mut counts = LinkedCounts::default();
    for p in periods {
        let key = verified_period_key(&tx, &p)?;
        let slot = saved_slot(&key, id);
        match p.kind.as_str() {
            "day" if p.first == p.last => {
                let wk = verified_period_key(&tx, &week_period(p.first))?;
                let ws = saved_slot(&wk, id);
                let mut q=tx.prepare("SELECT mode,map,role,cycle,outcome,kills,seconds,xp,extras,day_slot,day_tag,week_slot,week_tag FROM staged_events WHERE day=?1 AND (day_slot=?2 OR week_slot=?3)").map_err(unavailable)?;
                let mut rows = q
                    .query(params![p.first, slot.as_slice(), ws.as_slice()])
                    .map_err(unavailable)?;
                while let Some(r) = rows.next().map_err(unavailable)? {
                    let f = read_phase(r)?;
                    let ds: [u8; 32] = r.get(9).map_err(unavailable)?;
                    let dt: [u8; 16] = r.get(10).map_err(unavailable)?;
                    let stored_ws: [u8; 32] = r.get(11).map_err(unavailable)?;
                    let wt: [u8; 16] = r.get(12).map_err(unavailable)?;
                    if ds != slot
                        || stored_ws != ws
                        || ring::constant_time::verify_slices_are_equal(
                            &dt,
                            &phase_tag(&key, &slot, p.first, f.phase()),
                        )
                        .is_err()
                        || ring::constant_time::verify_slices_are_equal(
                            &wt,
                            &phase_tag(&wk, &ws, p.first, f.phase()),
                        )
                        .is_err()
                    {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    counts.staged += 1;
                    *counts.weeks.entry(week_period(p.first).first).or_default() += 1;
                }
            }
            "week" if p.last == p.first + 6 => {
                let mut q=tx.prepare("SELECT mode,map,role,cycle,outcome,kills,seconds,xp,extras,day,week_tag FROM week_pending WHERE day BETWEEN ?1 AND ?2 AND slot=?3").map_err(unavailable)?;
                let mut rows = q
                    .query(params![p.first, p.last, slot.as_slice()])
                    .map_err(unavailable)?;
                while let Some(r) = rows.next().map_err(unavailable)? {
                    let f = read_phase(r)?;
                    let day: i64 = r.get(9).map_err(unavailable)?;
                    let tag: [u8; 16] = r.get(10).map_err(unavailable)?;
                    if ring::constant_time::verify_slices_are_equal(
                        &tag,
                        &phase_tag(&key, &slot, day, f.phase()),
                    )
                    .is_err()
                    {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    counts.weekly += 1;
                    *counts.weeks.entry(p.first).or_default() += 1;
                }
            }
            "quota" if p.first == p.last => {
                let exists: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM receipt_quota WHERE day=?1 AND slot=?2)",
                        params![p.first, slot.as_slice()],
                        |r| r.get(0),
                    )
                    .map_err(unavailable)?;
                counts.receipt_days += i64::from(exists);
            }
            _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
        }
    }
    tx.rollback().map_err(unavailable)?;
    Ok(counts)
}
struct ReadPhase {
    mode: i64,
    map: i64,
    role: i64,
    cycle: String,
    outcome: i64,
    kills: Option<i64>,
    seconds: Option<i64>,
    xp: Option<i64>,
    encoded: Vec<u8>,
}
impl ReadPhase {
    fn phase(&self) -> PhaseFact<'_> {
        PhaseFact {
            mode: self.mode,
            map: self.map,
            role: self.role,
            cycle: &self.cycle,
            outcome: self.outcome,
            kills: self.kills,
            seconds: self.seconds,
            xp: self.xp,
            encoded: &self.encoded,
        }
    }
}
fn read_phase(r: &rusqlite::Row<'_>) -> R<ReadPhase> {
    Ok(ReadPhase {
        mode: r.get(0).map_err(unavailable)?,
        map: r.get(1).map_err(unavailable)?,
        role: r.get(2).map_err(unavailable)?,
        cycle: r.get(3).map_err(unavailable)?,
        outcome: r.get(4).map_err(unavailable)?,
        kills: r.get(5).map_err(unavailable)?,
        seconds: r.get(6).map_err(unavailable)?,
        xp: r.get(7).map_err(unavailable)?,
        encoded: r.get(8).map_err(unavailable)?,
    })
}
pub(crate) fn run_privacy_case_status(root: &Path, case: &str) -> R<()> {
    let id = hex::<16>(case).ok_or(StatusCode::BAD_REQUEST)?;
    let store = super::super::gate::PilotStore::open(root)?;
    let _lease = store.acquire()?;
    let rg = local_open(&store.registry())?;
    let st = local_open(&store.stage())?;
    store.identity(&rg, &st)?;
    let row:Option<StatusCaseRow>=rg.query_row("SELECT purpose,created_ms,challenge_expires_ms,confirmed_ms,credential_id FROM privacy_cases WHERE case_id=?1",[id.as_slice()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(unavailable)?;
    let Some((scope, created, expires, confirmed, subject)) = row else {
        return Err(StatusCode::GONE);
    };
    let now = crate::now_ms();
    let invalidated = created <= privacy_floor(&rg)?;
    let linked = if let Some(subject) = subject
        .filter(|_| !invalidated && created.div_euclid(DAY) >= now.div_euclid(DAY) - CASE_DAYS)
    {
        Some(linked_counts(&st, &subject)?)
    } else {
        None
    };
    println!(
        "{}",
        json!({"case_id":case,"purpose":scope,"created_ms":created,"challenge_expires_ms":expires,"confirmed":confirmed.is_some()&&!invalidated,"challenge_expired":now>expires||invalidated,"restore_invalidated":invalidated,"linked_temporary_counts":linked,"scope_only":true})
    );
    Ok(())
}

#[cfg(test)]
pub(super) fn verified_synthetic_case(
    registry: &mut Connection,
    scope: &str,
    c: Credential,
    now: i64,
) -> R<String> {
    let issued = issue(registry, scope, now)?;
    prove(
        registry,
        c,
        Confirm {
            version: 3,
            case: issued.challenge,
            purpose: scope.into(),
        },
        now + 1,
    )?;
    Ok(issued.case_id)
}
#[cfg(test)]
pub(super) fn unconfirmed_synthetic_case(
    registry: &mut Connection,
    scope: &str,
    now: i64,
) -> R<String> {
    Ok(issue(registry, scope, now)?.case_id)
}
#[test]
fn private_case_proof_is_scoped_single_use_and_never_telemetry() {
    let mut r = Connection::open_in_memory().unwrap();
    r.execute_batch(ACTIVITY).unwrap();
    r.execute(
        "INSERT INTO registry_control VALUES(1,randomblob(16),0)",
        [],
    )
    .unwrap();
    let day = 20818;
    let now = day * DAY + 100;
    activity(&mut r, cred(1), day, true, false).unwrap();
    activity(&mut r, cred(2), day, true, false).unwrap();
    let before:(i64,i64,i64)=r.query_row("SELECT new_registrations,active_installations,uploading_installations FROM activity_daily",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    let issued = issue(&mut r, "revoke", now).unwrap();
    let proof = |scope: &str| Confirm {
        version: 3,
        case: issued.challenge.clone(),
        purpose: scope.to_owned(),
    };
    assert_eq!(
        prove(&mut r, cred(1), proof("review"), now + 1),
        Err(StatusCode::GONE)
    );
    assert_eq!(
        prove(&mut r, cred(3), proof("revoke"), now + 1),
        Err(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(
        prove(
            &mut r,
            Credential {
                id: cred(1).id,
                hash: [7; 32]
            },
            proof("revoke"),
            now + 1
        ),
        Err(StatusCode::UNAUTHORIZED)
    );
    prove(&mut r, cred(1), proof("revoke"), now + 1).unwrap();
    prove(&mut r, cred(1), proof("revoke"), now + 2).unwrap();
    assert_eq!(
        prove(&mut r, cred(2), proof("revoke"), now + 2),
        Err(StatusCode::GONE)
    );
    assert_eq!(
        prove(&mut r, cred(1), proof("revoke"), now + DAY + 1),
        Err(StatusCode::GONE)
    );
    let after:(i64,i64,i64)=r.query_row("SELECT new_registrations,active_installations,uploading_installations FROM activity_daily",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(before, after);
    assert_eq!(pilot_registry_state(&r).unwrap(), (2, -1));
    let (bound, confirmed): ([u8; 16], i64) = r
        .query_row(
            "SELECT credential_id,confirmed_ms FROM privacy_cases",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((bound, confirmed), (cred(1).id, now + 1));
    assert_eq!(expire_inactive(&r, day + 8).unwrap(), 0);
    let count: i64 = r
        .query_row("SELECT count(*) FROM privacy_cases", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn verified_scope_inspection_is_read_only_and_does_not_recreate_expired_keys() {
    let mut stage = Connection::open_in_memory().unwrap();
    stage.execute_batch(STAGE).unwrap();
    let sample = 20818_i64;
    let day = sample - (sample + 3).rem_euclid(7);
    for id in 1..=2u8 {
        submit(
            &mut stage,
            cred(id),
            pilot_packet(id as u32, 1, day, id as u32),
            day,
            &[],
        )
        .unwrap();
    }
    for id in 1..=2u8 {
        submit(
            &mut stage,
            cred(id),
            pilot_packet(100 + id as u32, 1, day + 1, id as u32),
            day + 1,
            &[],
        )
        .unwrap();
    }
    finalize(&mut stage, day + GRACE + 1).unwrap();
    let before = totals(&stage);
    assert_eq!(
        linked_counts(&stage, &cred(1).id).unwrap(),
        LinkedCounts {
            staged: 1,
            weekly: 1,
            receipt_days: 0,
            weeks: [(day, 2)].into()
        }
    );
    assert_eq!(
        linked_counts(&stage, &cred(2).id).unwrap(),
        LinkedCounts {
            staged: 1,
            weekly: 1,
            receipt_days: 0,
            weeks: [(day, 2)].into()
        }
    );
    assert_eq!(
        linked_counts(&stage, &cred(3).id).unwrap(),
        LinkedCounts::default()
    );
    assert_eq!(totals(&stage), before);
    let day_key: i64 = stage
        .query_row(
            "SELECT count(*) FROM period_keys WHERE kind='day' AND first_day=?1",
            [day],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(day_key, 0);
    finalize(&mut stage, day + GRACE + 7).unwrap();
    assert_eq!(
        linked_counts(&stage, &cred(1).id).unwrap(),
        LinkedCounts::default()
    );
}

#[test]
fn recovered_pilot_invalidates_prior_private_proof_without_data_deletion() {
    let mut r = Connection::open_in_memory().unwrap();
    r.execute_batch(ACTIVITY).unwrap();
    r.execute(
        "INSERT INTO registry_control VALUES(1,randomblob(16),0)",
        [],
    )
    .unwrap();
    let mut d = Connection::open_in_memory().unwrap();
    d.execute_batch(STAGE).unwrap();
    let day = 20818;
    let now = day * DAY + 100;
    activity(&mut r, cred(1), day, true, false).unwrap();
    submit(&mut d, cred(1), pilot_packet(1, 1, day, 1), day, &[]).unwrap();
    let old = issue(&mut r, "review", now).unwrap();
    let proof = || Confirm {
        version: 3,
        case: old.challenge.clone(),
        purpose: "review".into(),
    };
    prove(&mut r, cred(1), proof(), now + 1).unwrap();
    restrict_recovered_pilot(&mut d, &r, now + 2).unwrap();
    assert_eq!(
        prove(&mut r, cred(1), proof(), now + 3),
        Err(StatusCode::GONE)
    );
    let new = issue(&mut r, "review", now + 3).unwrap();
    prove(
        &mut r,
        cred(1),
        Confirm {
            version: 3,
            case: new.challenge,
            purpose: "review".into(),
        },
        now + 4,
    )
    .unwrap();
    assert_eq!(totals(&d).0, 1);
    assert_eq!(
        pilot_registry_state(&r).unwrap(),
        (1, (now + 1).div_euclid(DAY))
    );
}

#[tokio::test]
async fn privacy_only_guarded_http_confirms_case_without_intake_or_backup_receipt() {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut random = [0u8; 16];
    SystemRandom::new().fill(&mut random).unwrap();
    let root = std::env::temp_dir().join(format!("v3-privacy-guarded-{}", hex_string(&random)));
    run_init(&root).unwrap();
    let key = Ed25519KeyPair::from_seed_unchecked(&[23; 32]).unwrap();
    std::fs::write(
        root.join("ledger.pub"),
        hex_string(key.public_key().as_ref()),
    )
    .unwrap();
    let store = super::super::gate::PilotStore::open_for_test(&root).unwrap();
    let now = crate::now_ms();
    let token_id = [91u8; 16];
    let token_secret = [92u8; 32];
    let token = format!("{}.{}", hex_string(&token_id), hex_string(&token_secret));
    let subject = Credential {
        id: token_id,
        hash: Sha256::digest(token_secret).into(),
    };
    let issued = {
        let mut r = local_open(&store.registry()).unwrap();
        activity(&mut r, subject, now.div_euclid(DAY), true, false).unwrap();
        issue(&mut r, "review", now).unwrap()
    };
    assert!(!root.join("receipt.json").exists());
    let state = LocalHttp {
        registry: store.registry(),
        aggregate: store.stage(),
        gate: Arc::new(Semaphore::new(1)),
        cycles: Arc::new(Vec::new()),
        store: Some(Arc::new(store.clone())),
        trusted: Arc::new("x-real-ip".into()),
        proxy_key: Some([0xab; 32]),
        quota: QuotaPolicy::maximum(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, done) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        axum::serve(listener, local_routes(state, false, true))
            .with_graceful_shutdown(async {
                let _ = done.await;
            })
            .await
            .unwrap();
    });
    async fn call(
        addr: std::net::SocketAddr,
        path: &str,
        token: &str,
        proxy: &str,
        body: &str,
        status: u16,
    ) {
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        sock.write_all(format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nX-App-V3-Proxy: {proxy}\r\nX-Real-IP: 192.0.2.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(10), sock.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "unexpected status for {path}"
        );
    }
    let body = json!({"version":3,"case":issued.challenge,"purpose":"review"}).to_string();
    let path = "/api/app/v3/privacy/confirm";
    let proxy = "ab".repeat(32);
    call(
        addr,
        "/api/app/v3/register",
        &token,
        &proxy,
        r#"{"version":3}"#,
        404,
    )
    .await;
    call(
        addr,
        "/api/app/v3/activity",
        &token,
        &proxy,
        r#"{"version":3}"#,
        404,
    )
    .await;
    call(addr, path, &token, &"aa".repeat(32), &body, 403).await;
    call(addr, path, &token, &proxy, &body, 204).await;
    call(addr, path, &token, &proxy, &body, 204).await;
    let wrong = format!("{}.{}", "93".repeat(16), "94".repeat(32));
    call(addr, path, &wrong, &proxy, &body, 401).await;
    call(addr, path, &token, &proxy, &body, 204).await;
    call(addr, path, &token, &proxy, &body, 429).await;
    stop.send(()).unwrap();
    task.await.unwrap();
    let r = local_open(&store.registry()).unwrap();
    let d = local_open(&store.stage()).unwrap();
    let counts:(i64,i64,i64)=r.query_row("SELECT new_registrations,active_installations,uploading_installations FROM activity_daily",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(counts, (1, 1, 0));
    assert_eq!(totals(&d).0, 0);
    let bound: [u8; 16] = r
        .query_row("SELECT credential_id FROM privacy_cases", [], |r| r.get(0))
        .unwrap();
    assert_eq!(bound, token_id);
    drop(r);
    drop(d);
    drop(store);
    for e in std::fs::read_dir(&root).unwrap() {
        let e = e.unwrap();
        assert!(e.file_type().unwrap().is_file());
        std::fs::remove_file(e.path()).unwrap();
    }
    std::fs::remove_dir(&root).unwrap();
}

#[cfg(test)]
pub(super) fn synthetic_cases(registry: &mut Connection) -> R<serde_json::Value> {
    let now = crate::now_ms();
    Ok(
        json!({"review":issue(registry,"review",now)?,"correction":issue(registry,"correction",now)?,"revoke":issue(registry,"revoke",now)?,"erase":issue(registry,"erase",now)?}),
    )
}
#[test]
fn recovered_private_proof_stays_invalid_after_same_day_clock_catches_up() {
    let mut r = Connection::open_in_memory().unwrap();
    r.execute_batch(ACTIVITY).unwrap();
    r.execute(
        "INSERT INTO registry_control VALUES(1,randomblob(16),0)",
        [],
    )
    .unwrap();
    let mut d = Connection::open_in_memory().unwrap();
    d.execute_batch(STAGE).unwrap();
    let day = 20818;
    let morning = day * DAY + 100;
    let later = morning + 3_600_000;
    activity(&mut r, cred(1), day, true, false).unwrap();
    submit(&mut d, cred(1), pilot_packet(1, 1, day, 1), day, &[]).unwrap();
    let old = issue(&mut r, "review", later).unwrap();
    let proof = || Confirm {
        version: 3,
        case: old.challenge.clone(),
        purpose: "review".into(),
    };
    prove(&mut r, cred(1), proof(), later + 1).unwrap();
    restrict_recovered_pilot(&mut d, &r, morning + 1).unwrap();
    assert_eq!(privacy_floor(&r).unwrap(), later);
    assert_eq!(
        prove(&mut r, cred(1), proof(), later + 2),
        Err(StatusCode::GONE)
    );
    let new = issue(&mut r, "review", later + 3).unwrap();
    prove(
        &mut r,
        cred(1),
        Confirm {
            version: 3,
            case: new.challenge,
            purpose: "review".into(),
        },
        later + 4,
    )
    .unwrap();
    assert_eq!(totals(&d).0, 1);
}
