//! Explicit operator commands. No network calls, daemon startup or rollout.
//! The off-host signer independently checks the exported bytes and keeps the
//! Ed25519 private key out of the web service. Transfers are explicit operator
//! actions over the already authenticated SSH channel, never by the client.
use super::super::gate::{self, Chunk, Envelope, PilotStore, Receipt, Verified};
use super::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::io::Write;
const FRESH: i64 = 48 * 60 * 60 * 1000;
const MAX_MANIFEST: usize = 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u32,
    store_id: String,
    serial: i64,
    previous_receipt_sha256: Option<String>,
    started_ms: i64,
    stage_sha256: String,
    activity_sha256: String,
    stage_bytes: u64,
    activity_bytes: u64,
    stage_seq: i64,
    registry_seq: i64,
    sealed_through: i64,
    stage_cursor: i64,
    archive_cursor: i64,
    archive_chain: Vec<Chunk>,
    new_chunk: Option<Chunk>,
}
fn same_chunk(a: &Chunk, b: &Chunk) -> bool {
    a.first == b.first
        && a.through == b.through
        && a.sha256 == b.sha256
        && a.logical_sha256 == b.logical_sha256
}
fn archive_name(c: &Chunk) -> String {
    format!("sealed-{}-{}.db", c.first, c.through)
}
fn sync_dir(path: &Path) -> R<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(path)
            .and_then(|f| f.sync_all())
            .map_err(unavailable)?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
fn fresh_file(path: &Path, bytes: &[u8]) -> R<()> {
    let mut opt = std::fs::OpenOptions::new();
    opt.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    let mut f = opt.open(path).map_err(unavailable)?;
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(unavailable)?;
    sync_dir(path.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)
}
fn atomic_replace(path: &Path, bytes: &[u8]) -> R<()> {
    let parent = path.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let mut nonce = [0u8; 16];
    SystemRandom::new().fill(&mut nonce).map_err(unavailable)?;
    let temp = parent.join(format!(".pending-{}", hex_string(&nonce)));
    fresh_file(&temp, bytes)?;
    std::fs::rename(&temp, path).map_err(unavailable)?;
    sync_dir(parent)
}
fn ensure_dir(path: &Path) -> R<PathBuf> {
    if !path.exists() {
        private_new_dir(path)?;
    }
    gate::private_root(path)
}
fn copy_verified(source: &Path, dest: &Path, expected: [u8; 32]) -> R<()> {
    if digest_file(source)? != expected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if dest.exists() {
        if digest_file(dest)? != expected {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        return Ok(());
    }
    let mut from = std::fs::File::open(source).map_err(unavailable)?;
    let mut opt = std::fs::OpenOptions::new();
    opt.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    let mut out = opt.open(dest).map_err(unavailable)?;
    std::io::copy(&mut from, &mut out).map_err(unavailable)?;
    out.sync_all().map_err(unavailable)?;
    drop(out);
    if digest_file(dest)? != expected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    sync_dir(dest.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)
}
fn read_bundle(dir: &Path) -> R<Bundle> {
    let d = gate::private_root(dir)?;
    serde_json::from_slice(&gate::capped_read(&d.join("manifest.json"), MAX_MANIFEST)?)
        .map_err(unavailable)
}
fn verify_database(path: &Path, expected: [u8; 32], size: u64, id: i64) -> R<Connection> {
    if digest_file(path)? != expected || std::fs::metadata(path).map_err(unavailable)?.len() != size
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let db = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(unavailable)?;
    if db
        .pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))
        .map_err(unavailable)?
        != id
        || db
            .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .map_err(unavailable)?
            != "ok"
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let pages: i64 = db
        .pragma_query_value(None, "page_count", |r| r.get(0))
        .map_err(unavailable)?;
    let page_size: i64 = db
        .pragma_query_value(None, "page_size", |r| r.get(0))
        .map_err(unavailable)?;
    let free: i64 = db
        .pragma_query_value(None, "freelist_count", |r| r.get(0))
        .map_err(unavailable)?;
    if pages <= 0
        || page_size <= 0
        || (pages as u64).checked_mul(page_size as u64) != Some(size)
        || free != 0
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut path_os = path.as_os_str().to_os_string();
        path_os.push(suffix);
        if PathBuf::from(path_os).exists() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    if digest_file(path)? != expected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(db)
}
fn verify_bundle_files(dir: &Path, m: &Bundle) -> R<()> {
    let lineage = hex::<16>(&m.store_id).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let stage_hash = hex::<32>(&m.stage_sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let activity_hash = hex::<32>(&m.activity_sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let st = verify_database(
        &dir.join("stage.db"),
        stage_hash,
        m.stage_bytes,
        gate::STAGE_ID,
    )?;
    let rg = verify_database(
        &dir.join("activity.db"),
        activity_hash,
        m.activity_bytes,
        gate::REGISTRY_ID,
    )?;
    let (store, cursor): ([u8; 16], i64) = st
        .query_row(
            "SELECT store_id,closed_through FROM archive_control",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(unavailable)?;
    let rstore: [u8; 16] = rg
        .query_row("SELECT store_id FROM registry_control", [], |r| r.get(0))
        .map_err(unavailable)?;
    let stage_seq: i64 = st
        .query_row("SELECT seq FROM continuity", [], |r| r.get(0))
        .map_err(unavailable)?;
    let registry_seq: i64 = rg
        .query_row("SELECT seq FROM registry_control", [], |r| r.get(0))
        .map_err(unavailable)?;
    let sealed: i64 = st
        .query_row("SELECT day FROM sealed_watermark", [], |r| r.get(0))
        .map_err(unavailable)?;
    let (serial, previous): (i64, Option<Vec<u8>>) = st
        .query_row("SELECT serial,digest FROM ledger_control", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(unavailable)?;
    if m.version != 1
        || store != lineage
        || rstore != lineage
        || cursor != m.stage_cursor
        || stage_seq != m.stage_seq
        || registry_seq != m.registry_seq
        || sealed != m.sealed_through
        || serial.checked_add(1) != Some(m.serial)
        || previous.as_ref().map(|x| hex_string(x)) != m.previous_receipt_sha256
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if let Some(chunk) = &m.new_chunk {
        let Some((store, first, through, _, logical, Some(digest))) = pending_archive(&st)? else {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        };
        if store != lineage
            || first != chunk.first
            || through != chunk.through
            || hex_string(&logical) != chunk.logical_sha256
            || hex_string(&digest) != chunk.sha256
            || m.archive_cursor != through
            || first != cursor + 1
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else if m.archive_cursor != cursor {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn export_inner(store: &PilotStore, dest: &Path, now: i64) -> R<Bundle> {
    let _lease = store.acquire()?;
    let usage = store.precheck()?;
    let root = store.root();
    if !dest.is_absolute()
        || dest.exists()
        || std::fs::canonicalize(dest.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)
            .map_err(unavailable)?
            != root
        || !dest
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .starts_with("export-")
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut st = local_open(&store.stage())?;
    let rg = local_open(&store.registry())?;
    let prior = reconcile_receipt(store, &rg, &mut st, now)?;
    let (lineage, cursor, _, sealed) = store.identity(&rg, &st)?;
    let (stage_seq, registry_seq) = store.continuity(&rg, &st)?;
    let today = now.div_euclid(DAY);
    let expired:bool=st.query_row("SELECT EXISTS(SELECT 1 FROM staged_events WHERE day<?1) OR EXISTS(SELECT 1 FROM week_pending WHERE day+6-((day+3)%7)<?1)",[today-GRACE],|r|r.get(0)).map_err(unavailable)?;
    let expired_registry: bool = rg
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM registrations WHERE coalesce(last_active,first_day)<?1)",
            [today - 90],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    let maintenance: i64 = st
        .query_row("SELECT maintenance_day FROM continuity", [], |r| r.get(0))
        .map_err(unavailable)?;
    if expired || expired_registry || maintenance < today - 1 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut chain = prior
        .as_ref()
        .map(|x| x.receipt.archive_chain.clone())
        .unwrap_or_default();
    let mut new = None;
    let mut new_path = None;
    if let Some((store_id, first, through, k, logical, Some(digest))) = pending_archive(&st)? {
        if store_id != lineage || first != cursor + 1 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let source = archive_dir(store)?.join(format!("sealed-{first}-{through}.db"));
        let proof = inspect_archive(&source)?;
        if (
            proof.store,
            proof.first,
            proof.through,
            proof.k,
            proof.logical,
        ) != (lineage, first, through, k, logical)
            || proof.digest.as_slice() != digest
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let chunk = Chunk {
            first,
            through,
            sha256: hex_string(&proof.digest),
            logical_sha256: hex_string(&logical),
        };
        chain.push(chunk.clone());
        new = Some(chunk);
        new_path = Some(source);
    } else if pending_archive(&st)?.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut estimate = std::fs::metadata(store.stage())
        .map_err(unavailable)?
        .len()
        .saturating_add(
            std::fs::metadata(store.registry())
                .map_err(unavailable)?
                .len(),
        );
    if let Some(ref path) = new_path {
        estimate = estimate.saturating_add(std::fs::metadata(path).map_err(unavailable)?.len());
    }
    // Export scratch and local transport copies count against the dedicated
    // volume too; never reserve from the website disk.
    if estimate.saturating_add(32 * 1024 * 1024) > usage.storage_available
        || usage.available < gate::RESERVE && !cfg!(test)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    private_new_dir(dest)?;
    let stage = dest.join("stage.db");
    let activity = dest.join("activity.db");
    st.execute(
        "VACUUM main INTO ?1",
        [stage.to_str().ok_or(StatusCode::SERVICE_UNAVAILABLE)?],
    )
    .map_err(unavailable)?;
    rg.execute(
        "VACUUM main INTO ?1",
        [activity.to_str().ok_or(StatusCode::SERVICE_UNAVAILABLE)?],
    )
    .map_err(unavailable)?;
    for p in [&stage, &activity] {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(p)
            .and_then(|f| f.sync_all())
            .map_err(unavailable)?;
    }
    if let (Some(chunk), Some(path)) = (&new, &new_path) {
        copy_verified(
            path,
            &dest.join(archive_name(chunk)),
            hex::<32>(&chunk.sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        )?;
    }
    let manifest = Bundle {
        version: 1,
        store_id: hex_string(&lineage),
        serial: prior.as_ref().map_or(1, |r| r.receipt.serial + 1),
        previous_receipt_sha256: prior.as_ref().map(|r| hex_string(&r.digest)),
        started_ms: now,
        stage_sha256: hex_string(&digest_file(&stage)?),
        activity_sha256: hex_string(&digest_file(&activity)?),
        stage_bytes: std::fs::metadata(&stage).map_err(unavailable)?.len(),
        activity_bytes: std::fs::metadata(&activity).map_err(unavailable)?.len(),
        stage_seq,
        registry_seq,
        sealed_through: sealed,
        stage_cursor: cursor,
        archive_cursor: chain.last().map_or(-1, |c| c.through),
        archive_chain: chain,
        new_chunk: new,
    };
    verify_bundle_files(dest, &manifest)?;
    fresh_file(
        &dest.join("manifest.json"),
        &serde_json::to_vec(&manifest).map_err(unavailable)?,
    )?;
    store.postcheck()?;
    Ok(manifest)
}
fn read_key(dir: &Path) -> R<Ed25519KeyPair> {
    let dir = gate::private_root(dir)?;
    let bytes = gate::capped_read(&dir.join("signing.pk8"), 4096)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(dir.join("signing.pk8"))
            .map_err(unavailable)?
            .permissions()
            .mode()
            & 0o077
            != 0
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ed25519KeyPair::from_pkcs8(&bytes).map_err(unavailable)
}
pub(crate) fn run_keygen(dir: &Path) -> R<()> {
    private_new_dir(dir)?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(unavailable)?;
    let parsed = Ed25519KeyPair::from_pkcs8(key.as_ref()).map_err(unavailable)?;
    fresh_file(&dir.join("signing.pk8"), key.as_ref())?;
    fresh_file(
        &dir.join("ledger.pub"),
        hex_string(parsed.public_key().as_ref()).as_bytes(),
    )
}
pub(crate) fn run_vault_init(vault: &Path, keydir: &Path) -> R<()> {
    let key = read_key(keydir)?;
    private_new_dir(vault)?;
    for d in ["archives", "receipts", "snapshots"] {
        private_new_dir(&vault.join(d))?;
    }
    fresh_file(
        &vault.join("ledger.pub"),
        hex_string(key.public_key().as_ref()).as_bytes(),
    )
}
fn vault_public(vault: &Path) -> R<[u8; 32]> {
    gate::private_root(vault)?;
    let b = gate::capped_read(&vault.join("ledger.pub"), 128)?;
    hex::<32>(std::str::from_utf8(&b).map_err(unavailable)?.trim())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}
fn receipt_path(vault: &Path, serial: i64) -> PathBuf {
    vault.join("receipts").join(format!("{serial}.json"))
}
fn snapshot_path(vault: &Path, serial: i64) -> PathBuf {
    vault.join("snapshots").join(serial.to_string())
}
fn verify_vault_history(vault: &Path, public: [u8; 32], now: i64) -> R<Option<Verified>> {
    if vault_public(vault)? != public {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    for d in ["archives", "receipts", "snapshots"] {
        gate::private_root(&vault.join(d))?;
    }
    // Immutable receipt filenames, not a mutable latest pointer, establish
    // authoritative highest serial. A crash before publishing latest or a
    // stale latest pointer cannot make the vault sign an older sequence.
    let mut serials = Vec::new();
    for entry in std::fs::read_dir(vault.join("receipts")).map_err(unavailable)? {
        let entry = entry.map_err(unavailable)?;
        if !entry.file_type().map_err(unavailable)?.is_file() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let name = entry.file_name();
        let n = name
            .to_str()
            .and_then(|x| x.strip_suffix(".json"))
            .and_then(|x| x.parse::<i64>().ok())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if n <= 0 || n > 100000 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        serials.push(n);
    }
    serials.sort_unstable();
    if serials.is_empty() {
        if vault.join("latest.receipt.json").exists() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        return Ok(None);
    }
    if serials.iter().copied().ne(1..=serials.len() as i64) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let last_serial = *serials.last().unwrap();
    let last = gate::verify_envelope_mode(
        &gate::capped_read(&receipt_path(vault, last_serial), MAX_MANIFEST)?,
        public,
        now,
        false,
    )?;
    let latest = vault.join("latest.receipt.json");
    if latest.exists() {
        let pointer = gate::verify_envelope_mode(
            &gate::capped_read(&latest, MAX_MANIFEST)?,
            public,
            now,
            false,
        )?;
        if pointer.receipt.serial > last_serial
            || pointer.store != last.store
            || gate::verify_envelope_mode(
                &gate::capped_read(&receipt_path(vault, pointer.receipt.serial), MAX_MANIFEST)?,
                public,
                now,
                false,
            )?
            .digest
                != pointer.digest
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    let mut previous: Option<Verified> = None;
    for serial in 1..=last.receipt.serial {
        let bytes = gate::capped_read(&receipt_path(vault, serial), MAX_MANIFEST)?;
        let v = gate::verify_envelope_mode(&bytes, public, now, false)?;
        if v.receipt.serial != serial
            || previous.as_ref().map(|x| hex_string(&x.digest)) != v.receipt.previous_receipt_sha256
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if let Some(p) = previous.as_ref() {
            let (a, b) = (&p.receipt, &v.receipt);
            if p.store != v.store
                || b.snapshot_started_ms < a.snapshot_started_ms
                || b.verified_ms < a.verified_ms
                || b.sealed_through < a.sealed_through
                || b.stage_seq < a.stage_seq
                || b.registry_seq < a.registry_seq
                || b.archive_chain.len() < a.archive_chain.len()
                || !a
                    .archive_chain
                    .iter()
                    .zip(&b.archive_chain)
                    .all(|(x, y)| same_chunk(x, y))
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        previous = Some(v);
    }
    if previous.as_ref().map(|x| x.digest) != Some(last.digest) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Verify every immutable chunk in the trusted complete external history.
    for c in &last.receipt.archive_chain {
        let proof = inspect_archive(&vault.join("archives").join(archive_name(c)))?;
        if proof.store != last.store
            || proof.first != c.first
            || proof.through != c.through
            || hex_string(&proof.digest) != c.sha256
            || hex_string(&proof.logical) != c.logical_sha256
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ok(Some(last))
}
fn verify_receipt_bundle(r: &Receipt, m: &Bundle) -> bool {
    r.version == 1
        && r.store_id == m.store_id
        && r.serial == m.serial
        && r.previous_receipt_sha256 == m.previous_receipt_sha256
        && r.snapshot_started_ms == m.started_ms
        && r.snapshot_expires_ms == m.started_ms.saturating_add(FRESH)
        && r.stage_sha256 == m.stage_sha256
        && r.registry_sha256 == m.activity_sha256
        && r.stage_bytes == m.stage_bytes
        && r.registry_bytes == m.activity_bytes
        && r.stage_seq == m.stage_seq
        && r.registry_seq == m.registry_seq
        && r.sealed_through == m.sealed_through
        && r.archive_cursor == m.archive_cursor
        && r.archive_chain.len() == m.archive_chain.len()
        && r.archive_chain
            .iter()
            .zip(&m.archive_chain)
            .all(|(a, b)| same_chunk(a, b))
}
fn acquire_vault(vault: &Path) -> R<std::fs::File> {
    let vault = gate::private_root(vault)?;
    let lock = vault.join("vault.lock");
    if !lock.exists() {
        fresh_file(&lock, b"")?;
    }
    gate::regular(&lock)?;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock)
        .map_err(unavailable)?;
    f.try_lock().map_err(unavailable)?;
    Ok(f)
}
fn sign_inner(
    bundle: &Path,
    vault: &Path,
    key: &Ed25519KeyPair,
    now: i64,
    protected: bool,
) -> R<Verified> {
    if !protected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let m = read_bundle(bundle)?;
    if m.started_ms <= 0 || now < m.started_ms || now > m.started_ms.saturating_add(FRESH) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    verify_bundle_files(bundle, &m)?;
    let public: [u8; 32] = key.public_key().as_ref().try_into().map_err(unavailable)?;
    let _guard = acquire_vault(vault)?;
    let prior = verify_vault_history(vault, public, now)?;
    if let Some(p) = &prior {
        if p.receipt.serial == m.serial && verify_receipt_bundle(&p.receipt, &m) {
            atomic_replace(
                &vault.join("latest.receipt.json"),
                &gate::capped_read(&receipt_path(vault, p.receipt.serial), MAX_MANIFEST)?,
            )?;
            return Ok(p.clone());
        }
    }
    if prior.as_ref().map_or(1, |x| x.receipt.serial + 1) != m.serial
        || prior.as_ref().map(|x| hex_string(&x.digest)) != m.previous_receipt_sha256
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let old_chain = prior
        .as_ref()
        .map(|p| p.receipt.archive_chain.as_slice())
        .unwrap_or(&[]);
    if m.archive_chain.len() != old_chain.len() + usize::from(m.new_chunk.is_some())
        || !old_chain
            .iter()
            .zip(&m.archive_chain)
            .all(|(a, b)| same_chunk(a, b))
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if let Some(c) = &m.new_chunk {
        if !m.archive_chain.last().is_some_and(|x| same_chunk(x, c)) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let source = bundle.join(archive_name(c));
        let p = inspect_archive(&source)?;
        if hex_string(&p.store) != m.store_id
            || p.first != c.first
            || p.through != c.through
            || hex_string(&p.digest) != c.sha256
            || hex_string(&p.logical) != c.logical_sha256
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        copy_verified(
            &source,
            &vault.join("archives").join(archive_name(c)),
            p.digest,
        )?;
    }
    let snap = snapshot_path(vault, m.serial);
    ensure_dir(&snap)?;
    for (name, digest) in [
        ("stage.db", &m.stage_sha256),
        ("activity.db", &m.activity_sha256),
    ] {
        copy_verified(
            &bundle.join(name),
            &snap.join(name),
            hex::<32>(digest).ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        )?;
    }
    let manifest_bytes = serde_json::to_vec(&m).map_err(unavailable)?;
    if snap.join("manifest.json").exists() {
        if gate::capped_read(&snap.join("manifest.json"), MAX_MANIFEST)? != manifest_bytes {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else {
        fresh_file(&snap.join("manifest.json"), &manifest_bytes)?;
    }
    verify_bundle_files(&snap, &m)?;
    let immutable = receipt_path(vault, m.serial);
    let bytes = if immutable.exists() {
        let bytes = gate::capped_read(&immutable, MAX_MANIFEST)?;
        let v = gate::verify_envelope_mode(&bytes, public, now, false)?;
        if !verify_receipt_bundle(&v.receipt, &m) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        bytes
    } else {
        let r = Receipt {
            version: 1,
            store_id: m.store_id.clone(),
            serial: m.serial,
            previous_receipt_sha256: m.previous_receipt_sha256.clone(),
            snapshot_started_ms: m.started_ms,
            verified_ms: now,
            snapshot_expires_ms: m.started_ms + FRESH,
            protected_temporary_vault: true,
            stage_sha256: m.stage_sha256.clone(),
            registry_sha256: m.activity_sha256.clone(),
            stage_bytes: m.stage_bytes,
            registry_bytes: m.activity_bytes,
            stage_seq: m.stage_seq,
            registry_seq: m.registry_seq,
            sealed_through: m.sealed_through,
            archive_cursor: m.archive_cursor,
            archive_chain: m.archive_chain.clone(),
        };
        let payload = serde_json::to_string(&r).map_err(unavailable)?;
        let signed = Envelope {
            signature: hex_string(key.sign(&gate::receipt_signing_bytes(&payload)).as_ref()),
            payload,
        };
        let bytes = serde_json::to_vec(&signed).map_err(unavailable)?;
        // Validate before writing a signed artifact to the authority.
        gate::verify_envelope(&bytes, public, now)?;
        fresh_file(&immutable, &bytes)?;
        bytes
    };
    atomic_replace(&vault.join("latest.receipt.json"), &bytes)?;
    let latest =
        verify_vault_history(vault, public, now)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    gc_vault_inner(vault, public, now)?;
    Ok(latest)
}
fn gc_vault_inner(vault: &Path, public: [u8; 32], now: i64) -> R<()> {
    let Some(last) = verify_vault_history(vault, public, now)? else {
        return Ok(());
    };
    let snapshots = gate::private_root(&vault.join("snapshots"))?;
    for entry in std::fs::read_dir(&snapshots).map_err(unavailable)? {
        let entry = entry.map_err(unavailable)?;
        let serial: i64 = entry
            .file_name()
            .to_string_lossy()
            .parse()
            .map_err(unavailable)?;
        if serial <= 0 || serial > last.receipt.serial {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let r = gate::verify_envelope_mode(
            &gate::capped_read(&receipt_path(vault, serial), MAX_MANIFEST)?,
            public,
            now,
            false,
        )?;
        if now <= r.receipt.snapshot_expires_ms {
            continue;
        }
        let path = gate::private_root(&entry.path())?;
        if path.parent() != Some(snapshots.as_path()) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let allowed = ["stage.db", "activity.db", "manifest.json"];
        for file in std::fs::read_dir(&path).map_err(unavailable)? {
            let file = file.map_err(unavailable)?;
            if !allowed.contains(&file.file_name().to_string_lossy().as_ref())
                || !file.file_type().map_err(unavailable)?.is_file()
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        for name in allowed {
            let p = path.join(name);
            if p.exists() {
                std::fs::remove_file(p).map_err(unavailable)?;
            }
        }
        std::fs::remove_dir(&path).map_err(unavailable)?;
        sync_dir(&snapshots)?;
    }
    Ok(())
}
fn import_inner(store: &PilotStore, receipt_file: &Path, now: i64) -> R<()> {
    let _lease = store.acquire()?;
    let bytes = gate::capped_read(receipt_file, MAX_MANIFEST)?;
    let v = gate::verify_envelope(&bytes, store.public_key(), now)?;
    let mut st = local_open(&store.stage())?;
    let rg = local_open(&store.registry())?;
    let (lineage, cursor, last, sealed) = store.identity(&rg, &st)?;
    let (stseq, rgseq) = store.continuity(&rg, &st)?;
    if v.store != lineage
        || v.receipt.sealed_through > sealed
        || v.receipt.stage_seq > stseq
        || v.receipt.registry_seq > rgseq
        || v.receipt.archive_cursor < cursor
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if v.receipt.archive_cursor == cursor {
        if v.last_archive_digest.as_ref().map(|x| x.as_slice()) != last.as_deref() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else {
        proof_from_signed_pending(store, &st, &v)?;
    }
    // Validate serial/continuity before replacing the receipt file, but
    // commit it together with archive cursor if needed only in reconcile.
    {
        let tx = st
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        gate::check_and_record_receipt(&tx, &v)?;
        tx.rollback().map_err(unavailable)?;
    }
    atomic_replace(&store.root().join("receipt.json"), &bytes)?;
    reconcile_receipt(store, &rg, &mut st, now)?;
    Ok(())
}
pub(crate) fn run_export(root: &Path, dest: &Path) -> R<()> {
    let store = PilotStore::open(root)?;
    let m = export_inner(&store, dest, crate::now_ms())?;
    println!(
        "{}",
        json!({"serial":m.serial,"archive_cursor":m.archive_cursor,"stage_bytes":m.stage_bytes,"activity_bytes":m.activity_bytes})
    );
    Ok(())
}
pub(crate) fn run_offhost_sign(bundle: &Path, vault: &Path, keydir: &Path) -> R<()> {
    let key = read_key(keydir)?;
    let protected = std::env::var("APP_V3_VAULT_PROTECTED").as_deref() == Ok("1");
    let r = sign_inner(bundle, vault, &key, crate::now_ms(), protected)?;
    println!(
        "{}",
        json!({"verified_serial":r.receipt.serial,"archive_cursor":r.receipt.archive_cursor,"temporary_snapshot_expires_ms":r.receipt.snapshot_expires_ms})
    );
    Ok(())
}
pub(crate) fn run_import_receipt(root: &Path, path: &Path) -> R<()> {
    import_inner(&PilotStore::open(root)?, path, crate::now_ms())
}
pub(crate) fn run_vault_gc(vault: &Path) -> R<()> {
    let _guard = acquire_vault(vault)?;
    gc_vault_inner(vault, vault_public(vault)?, crate::now_ms())
}
pub(crate) fn run_clean_export(root: &Path, path: &Path) -> R<()> {
    let store = PilotStore::open(root)?;
    let _lease = store.acquire()?;
    let p = gate::private_root(path)?;
    if p.parent() != Some(store.root())
        || !p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .starts_with("export-")
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let m = read_bundle(&p)?;
    let now = crate::now_ms();
    let ack = store
        .historical_receipt(now)?
        .is_some_and(|r| r.receipt.serial >= m.serial && r.receipt.store_id == m.store_id);
    if !ack && now <= m.started_ms.saturating_add(FRESH) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut names = vec![
        "stage.db".to_owned(),
        "activity.db".to_owned(),
        "manifest.json".to_owned(),
    ];
    if let Some(c) = m.new_chunk {
        names.push(archive_name(&c));
    }
    for e in std::fs::read_dir(&p).map_err(unavailable)? {
        let e = e.map_err(unavailable)?;
        if !names.contains(&e.file_name().to_string_lossy().to_string())
            || !e.file_type().map_err(unavailable)?.is_file()
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    for name in names {
        let f = p.join(name);
        if f.exists() {
            std::fs::remove_file(f).map_err(unavailable)?;
        }
    }
    std::fs::remove_dir(p).map_err(unavailable)?;
    sync_dir(store.root())
}
fn restore_inner(vault: &Path, root: &Path, public: [u8; 32], now: i64, test_mode: bool) -> R<()> {
    let _guard = acquire_vault(vault)?;
    let latest =
        verify_vault_history(vault, public, now)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if now > latest.receipt.snapshot_expires_ms {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let snap = snapshot_path(vault, latest.receipt.serial);
    let m = read_bundle(&snap)?;
    if !verify_receipt_bundle(&latest.receipt, &m) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    verify_bundle_files(&snap, &m)?;
    let (registry, stage) = gate::create_store(root)?;
    copy_verified(
        &snap.join("stage.db"),
        &stage,
        hex::<32>(&m.stage_sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
    )?;
    copy_verified(
        &snap.join("activity.db"),
        &registry,
        hex::<32>(&m.activity_sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
    )?;
    fresh_file(&root.join("ledger.pub"), hex_string(&public).as_bytes())?;
    let store = {
        #[cfg(test)]
        {
            if test_mode {
                PilotStore::open_for_test(root)?
            } else {
                PilotStore::open(root)?
            }
        }
        #[cfg(not(test))]
        {
            let _ = test_mode;
            PilotStore::open(root)?
        }
    };
    if let Some(c) = m.new_chunk {
        let d = archive_dir(&store)?;
        copy_verified(
            &vault.join("archives").join(archive_name(&c)),
            &d.join(archive_name(&c)),
            hex::<32>(&c.sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        )?;
    }
    for path in [store.stage(), store.registry()] {
        let db = local_open(&path)?;
        db.pragma_update(None, "journal_mode", "WAL")
            .map_err(unavailable)?;
        db.pragma_update(None, "secure_delete", "ON")
            .map_err(unavailable)?;
        checkpoint_secure(&db)?;
    }
    import_inner(&store, &receipt_path(vault, latest.receipt.serial), now)?;
    let _lease = store.acquire()?;
    let mut st = local_open(&store.stage())?;
    let rg = local_open(&store.registry())?;
    // Retention is recomputed at actual restore date, not the snapshot date.
    finalize(&mut st, now.div_euclid(DAY))?;
    expire_inactive(&rg, now.div_euclid(DAY))?;
    store.identity(&rg, &st)?;
    let (ss, rs) = store.continuity(&rg, &st)?;
    if ss < latest.receipt.stage_seq || rs < latest.receipt.registry_seq {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    store.postcheck()?;
    Ok(())
}
pub(crate) fn run_restore(vault: &Path, root: &Path, public_hex: &str) -> R<()> {
    let public = hex::<32>(public_hex).ok_or(StatusCode::BAD_REQUEST)?;
    restore_inner(vault, root, public, crate::now_ms(), false)
}

#[test]
fn offhost_operator_end_to_end_signed_chunks_restore_and_expiry() {
    // Two independent filesystem directories in a synthetic private root.
    // This proves the workflow, not that the owner's real PC vault is
    // encrypted/reachable or that a transfer has occurred.
    let mut nonce = [0u8; 16];
    SystemRandom::new().fill(&mut nonce).unwrap();
    let base = std::env::temp_dir().join(format!("v3-offhost-proof-{}", hex_string(&nonce)));
    private_new_dir(&base).unwrap();
    let server = base.join("server");
    let keys = base.join("keys");
    let vault = base.join("vault");
    run_init(&server).unwrap();
    run_keygen(&keys).unwrap();
    run_vault_init(&vault, &keys).unwrap();
    let public_bytes = gate::capped_read(&keys.join("ledger.pub"), 128).unwrap();
    fresh_file(&server.join("ledger.pub"), &public_bytes).unwrap();
    let store = PilotStore::open_for_test(&server).unwrap();
    let key = read_key(&keys).unwrap();
    let public = vault_public(&vault).unwrap();
    let now = crate::now_ms();
    let today = now.div_euclid(DAY);
    let b1 = server.join("export-first");
    export_inner(&store, &b1, now).unwrap();
    let first = sign_inner(&b1, &vault, &key, now + 1, true).unwrap();
    assert_eq!(first.receipt.serial, 1);
    let first_bytes = gate::capped_read(&receipt_path(&vault, 1), MAX_MANIFEST).unwrap();
    import_inner(&store, &receipt_path(&vault, 1), now + 2).unwrap();

    // Existing user data never enters this synthetic proof. Five fresh
    // internally generated raids, then simulated UTC retention expiration.
    let mut st = local_open(&store.stage()).unwrap();
    let mut rg = local_open(&store.registry()).unwrap();
    for i in 1..=5u8 {
        activity(&mut rg, cred(i), today, true, true).unwrap();
        submit(
            &mut st,
            cred(i),
            packet(i, 1, today - 30, "customs", Some(2)),
            today,
            &[],
        )
        .unwrap();
    }
    let later = now + 40 * DAY;
    finalize(&mut st, later.div_euclid(DAY)).unwrap();
    let (_, proof) = prepare_archive_file(
        &mut st,
        later.div_euclid(DAY),
        5,
        &archive_dir(&store).unwrap(),
    )
    .unwrap();
    drop(st);
    drop(rg);
    let b2 = server.join("export-second");
    let m2 = export_inner(&store, &b2, later).unwrap();
    assert_eq!(m2.serial, 2);
    assert_eq!(m2.archive_cursor, proof.through);
    let forged = server.join("export-forged");
    private_new_dir(&forged).unwrap();
    for entry in std::fs::read_dir(&b2).unwrap() {
        let e = entry.unwrap();
        assert!(e.file_type().unwrap().is_file());
        std::fs::copy(e.path(), forged.join(e.file_name())).unwrap();
    }
    std::fs::OpenOptions::new()
        .append(true)
        .open(forged.join("stage.db"))
        .unwrap()
        .write_all(b"synthetic tamper")
        .unwrap();
    assert!(sign_inner(&forged, &vault, &key, later + 1, true).is_err());
    assert_eq!(
        verify_vault_history(&vault, public, later + 1)
            .unwrap()
            .unwrap()
            .receipt
            .serial,
        1
    );
    let second = sign_inner(&b2, &vault, &key, later + 1, true).unwrap();
    assert_eq!(second.receipt.serial, 2);
    assert!(
        !snapshot_path(&vault, 1).exists(),
        "expired temporary snapshot must be removed"
    );
    assert!(
        vault
            .join("archives")
            .join(archive_name(second.receipt.archive_chain.last().unwrap()))
            .is_file()
    );
    import_inner(&store, &receipt_path(&vault, 2), later + 2).unwrap();
    let st = local_open(&store.stage()).unwrap();
    assert_eq!(totals(&st).0, 0);
    require_authoritative_archive(&st, &proof).unwrap();
    drop(st);

    // Stale pointer on external vault cannot roll back immutable ledger.
    atomic_replace(&vault.join("latest.receipt.json"), &first_bytes).unwrap();
    assert_eq!(
        verify_vault_history(&vault, public, later + 2)
            .unwrap()
            .unwrap()
            .receipt
            .serial,
        2
    );
    let restored = base.join("restored");
    restore_inner(&vault, &restored, public, later + 2, true).unwrap();
    let restored_store = PilotStore::open_for_test(&restored).unwrap();
    let st = local_open(&restored_store.stage()).unwrap();
    require_authoritative_archive(&st, &proof).unwrap();
    assert_eq!(totals(&st).0, 0);
    let rows: i64 = st
        .query_row("SELECT count(*) FROM closed_periods", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    drop(st);
    // Retrying exact bundle repairs latest and does not sign a new serial.
    assert_eq!(
        sign_inner(&b2, &vault, &key, later + 3, true)
            .unwrap()
            .receipt
            .serial,
        2
    );
    let latest = gate::verify_envelope(
        &gate::capped_read(&vault.join("latest.receipt.json"), MAX_MANIFEST).unwrap(),
        public,
        later + 3,
    )
    .unwrap();
    assert_eq!(latest.receipt.serial, 2);

    let after = second.receipt.snapshot_expires_ms + 1;
    gc_vault_inner(&vault, public, after).unwrap();
    assert!(!snapshot_path(&vault, 2).exists());
    let refused = base.join("refused-old-restore");
    assert!(restore_inner(&vault, &refused, public, after, true).is_err());
    assert!(!refused.exists());
    assert!(
        vault
            .join("archives")
            .join(archive_name(second.receipt.archive_chain.last().unwrap()))
            .is_file()
    );
    // Delete only files in this new synthetic test directory, no user paths.
    fn cleanup(base: &Path, p: &Path) {
        let resolved = std::fs::canonicalize(p).unwrap();
        assert!(resolved.starts_with(base));
        for e in std::fs::read_dir(&resolved).unwrap() {
            let e = e.unwrap();
            let ty = e.file_type().unwrap();
            assert!(!ty.is_symlink());
            if ty.is_dir() {
                cleanup(base, &e.path())
            } else {
                assert!(ty.is_file());
                std::fs::remove_file(e.path()).unwrap();
            }
        }
        std::fs::remove_dir(resolved).unwrap();
    }
    let safe = std::fs::canonicalize(&base).unwrap();
    cleanup(&safe, &safe);
}
