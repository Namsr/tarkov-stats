//! Explicit operator commands. No network calls, daemon startup or rollout.
//! The off-host signer independently checks the exported bytes and keeps the
//! Ed25519 private key out of the web service. Transfers are explicit operator
//! actions over the already authenticated SSH channel, never by the client.
use super::super::gate::{
    self, AnchorState, Chunk, Envelope, MAX_ANCHOR, PilotStore, Receipt, Verified,
};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    erasure: Option<erase::EraseRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    erasure_disposition: Option<erase::EraseDisposition>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PendingMarker {
    version: u32,
    store_id: String,
    serial: i64,
    started_ms: i64,
    expires_ms: i64,
    new_chunk: Option<Chunk>,
}
const MARKER: &str = "PENDING.json";
fn valid_chunk(c: &Chunk) -> bool {
    c.first >= 0
        && c.through >= c.first
        && c.through <= 1000000
        && hex::<32>(&c.sha256).is_some()
        && hex::<32>(&c.logical_sha256).is_some()
}
fn marker_for(m: &Bundle) -> PendingMarker {
    PendingMarker {
        version: 1,
        store_id: m.store_id.clone(),
        serial: m.serial,
        started_ms: m.started_ms,
        expires_ms: m.started_ms.saturating_add(FRESH),
        new_chunk: m.new_chunk.clone(),
    }
}
fn validate_marker(m: &PendingMarker) -> R<()> {
    if m.version != 1
        || hex::<16>(&m.store_id).is_none()
        || !(1..=100000).contains(&m.serial)
        || m.started_ms <= 0
        || m.started_ms.checked_add(FRESH) != Some(m.expires_ms)
        || m.new_chunk.as_ref().is_some_and(|c| !valid_chunk(c))
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn marker_bytes(m: &PendingMarker) -> R<Vec<u8>> {
    validate_marker(m)?;
    serde_json::to_vec(m).map_err(unavailable)
}
fn record_marker(dir: &Path, m: &PendingMarker) -> R<()> {
    let path = dir.join(MARKER);
    let bytes = marker_bytes(m)?;
    if path.exists() {
        if gate::capped_read(&path, MAX_MANIFEST)? != bytes {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else {
        fresh_file(&path, &bytes)?;
    }
    Ok(())
}
fn read_marker(dir: &Path) -> R<PendingMarker> {
    let m: PendingMarker =
        serde_json::from_slice(&gate::capped_read(&dir.join(MARKER), MAX_MANIFEST)?)
            .map_err(unavailable)?;
    validate_marker(&m)?;
    Ok(m)
}
fn require_marker(dir: &Path, m: &Bundle) -> R<()> {
    if marker_bytes(&read_marker(dir)?)? != marker_bytes(&marker_for(m))? {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn validate_manifest(m: &Bundle) -> R<()> {
    validate_marker(&marker_for(m))?;
    if m.version != 1
        || (m.serial == 1) != m.previous_receipt_sha256.is_none()
        || m.previous_receipt_sha256
            .as_deref()
            .is_some_and(|h| hex::<32>(h).is_none())
        || m.stage_bytes == 0
        || m.activity_bytes == 0
        || m.stage_bytes
            .checked_add(m.activity_bytes)
            .is_none_or(|n| n > gate::CAP)
        || hex::<32>(&m.stage_sha256).is_none()
        || hex::<32>(&m.activity_sha256).is_none()
        || m.stage_seq < 0
        || m.registry_seq < 0
        || m.stage_cursor < -1
        || m.archive_cursor < m.stage_cursor
        || m.sealed_through < m.archive_cursor
        || m.sealed_through > m.started_ms.div_euclid(DAY)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut cursor = -1i64;
    let mut stage_bound = m.stage_cursor == -1;
    for c in &m.archive_chain {
        if !valid_chunk(c) || cursor.checked_add(1) != Some(c.first) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        cursor = c.through;
        stage_bound |= cursor == m.stage_cursor;
    }
    if cursor != m.archive_cursor
        || !stage_bound
        || match &m.new_chunk {
            Some(c) => {
                !m.archive_chain
                    .last()
                    .is_some_and(|last| same_chunk(c, last))
                    || m.stage_cursor.checked_add(1) != Some(c.first)
            }
            None => m.stage_cursor != m.archive_cursor,
        }
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if m.erasure.is_some() != m.erasure_disposition.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if let Some(req) = &m.erasure
        && (!req.valid()
            || req.store_id != m.store_id
            || m.serial != req.base_serial + 1
            || m.previous_receipt_sha256.as_deref() != Some(req.base_digest.as_str())
            || m.new_chunk.is_some())
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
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
#[cfg(all(windows, not(test)))]
fn require_owner_acl(path: &Path) -> R<()> {
    use std::{
        ffi::c_void,
        mem::{offset_of, size_of},
        os::windows::ffi::OsStrExt,
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, LocalFree},
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
            DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetLengthSid,
            GetTokenInformation, IsValidSid, IsWellKnownSid, OWNER_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
            WinBuiltinAdministratorsSid, WinLocalSystemSid,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    struct Token(HANDLE);
    impl Drop for Token {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    struct Descriptor(PSECURITY_DESCRIPTOR);
    impl Drop for Descriptor {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }
    // SAFETY: all Win32 handles/pointers are owned by this scope; the
    // descriptor is freed only after parsing its validated DACL. The
    // aligned token buffer remains alive while its referenced SID is read.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let token = Token(token);
        let mut len = 0u32;
        GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len);
        if (len as usize) < size_of::<TOKEN_USER>() || len > 65536 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let mut aligned = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(
            token.0,
            TokenUser,
            aligned.as_mut_ptr().cast(),
            len,
            &mut len,
        ) == 0
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let current = (*aligned.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        if current.is_null() || IsValidSid(current) == 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut owner: PSID = null_mut();
        let mut acl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let status = GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        if status != 0 || descriptor.is_null() {
            if !descriptor.is_null() {
                LocalFree(descriptor);
            }
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let _descriptor = Descriptor(descriptor);
        if owner.is_null()
            || IsValidSid(owner) == 0
            || EqualSid(owner, current) == 0
            || acl.is_null()
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let mut info = ACL_SIZE_INFORMATION::default();
        if GetAclInformation(
            acl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ) == 0
            || info.AceCount > 128
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let mut owner_allow = false;
        for i in 0..info.AceCount {
            let mut raw: *mut c_void = null_mut();
            if GetAce(acl, i, &mut raw) == 0 || raw.is_null() {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let h = &*raw.cast::<ACE_HEADER>();
            // An ordinary deny ACE grants no access. All other unfamiliar
            // object/callback/conditional allow types fail closed.
            if h.AceType == 1 {
                continue;
            }
            if h.AceType != 0 {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let offset = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
            if (h.AceSize as usize) < offset + 8 {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let sid = raw.cast::<u8>().add(offset).cast::<c_void>();
            if IsValidSid(sid) == 0 || GetLengthSid(sid) as usize > (h.AceSize as usize) - offset {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            if EqualSid(sid, current) != 0 {
                owner_allow = true;
            } else if IsWellKnownSid(sid, WinLocalSystemSid) == 0
                && IsWellKnownSid(sid, WinBuiltinAdministratorsSid) == 0
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        if !owner_allow {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ok(())
}
// The owner machine is Windows. New raw backup/spool files must be
// protected at rest from their first byte, not written plaintext then
// encrypted. Native NTFS EFS marks both inheriting directories and files;
// require the actual attribute (and reject reparse points) in production.
// Linux owner-host protection is a separate verified operator gate; the
// Windows tests use only synthetic temporary fixtures without OS changes.
pub(super) fn require_owner_encryption(path: &Path) -> R<()> {
    #[cfg(all(windows, not(test)))]
    {
        use std::os::windows::fs::MetadataExt;
        const ENCRYPTED: u32 = 0x4000;
        const REPARSE: u32 = 0x0400;
        let attr = std::fs::symlink_metadata(path)
            .map_err(unavailable)?
            .file_attributes();
        if attr & ENCRYPTED == 0 || attr & REPARSE != 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        require_owner_acl(path)?;
    }
    #[cfg(any(not(windows), test))]
    let _ = path;
    Ok(())
}
pub(crate) fn run_owner_protection_check(path: &Path) -> R<()> {
    #[cfg(all(windows, not(test)))]
    {
        if !path.is_absolute() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        require_owner_encryption(path)?;
        println!("{}", json!({"native_efs_and_owner_acl":true}));
        Ok(())
    }
    #[cfg(any(not(windows), test))]
    {
        let _ = path;
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }
}
fn require_inheritance(parent: &Path, empty: &Path) -> R<()> {
    #[cfg(all(windows, not(test)))]
    {
        use std::os::windows::fs::MetadataExt;
        if std::fs::symlink_metadata(parent)
            .map_err(unavailable)?
            .file_attributes()
            & 0x4000
            != 0
        {
            require_owner_encryption(empty)?;
        }
    }
    #[cfg(any(not(windows), test))]
    let _ = (parent, empty);
    Ok(())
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
fn temp_name(parent: &Path) -> R<PathBuf> {
    let mut nonce = [0u8; 16];
    SystemRandom::new().fill(&mut nonce).map_err(unavailable)?;
    Ok(parent.join(format!(".pending-{}", hex_string(&nonce))))
}
fn create_private_file(path: &Path) -> R<std::fs::File> {
    let mut opt = std::fs::OpenOptions::new();
    opt.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    opt.open(path).map_err(unavailable)
}
fn write_temp(parent: &Path, bytes: &[u8]) -> R<PathBuf> {
    let temp = temp_name(parent)?;
    let mut f = create_private_file(&temp)?;
    require_inheritance(parent, &temp)?;
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(unavailable)?;
    drop(f);
    Ok(temp)
}
pub(super) fn fresh_file(path: &Path, bytes: &[u8]) -> R<()> {
    let parent = path.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let temp = write_temp(parent, bytes)?;
    let published = std::fs::hard_link(&temp, path).map_err(unavailable);
    std::fs::remove_file(&temp).map_err(unavailable)?;
    published?;
    sync_dir(parent)
}
fn atomic_replace(path: &Path, bytes: &[u8]) -> R<()> {
    let parent = path.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let temp = write_temp(parent, bytes)?;
    std::fs::rename(&temp, path).map_err(unavailable)?;
    sync_dir(parent)
}
fn ensure_dir(path: &Path) -> R<PathBuf> {
    if !path.exists() {
        private_new_dir(path)?;
    }
    gate::private_root(path)
}
fn bounded_regular(path: &Path, size: Option<u64>) -> R<u64> {
    gate::regular(path)?;
    let n = std::fs::metadata(path).map_err(unavailable)?.len();
    if n == 0 || n > gate::CAP || size.is_some_and(|s| s != n) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(n)
}
fn copy_verified(source: &Path, dest: &Path, expected: [u8; 32]) -> R<()> {
    let n = bounded_regular(source, None)?;
    if digest_file(source)? != expected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if dest.exists() {
        require_owner_encryption(dest)?;
        bounded_regular(dest, Some(n))?;
        return if digest_file(dest)? == expected {
            Ok(())
        } else {
            Err(StatusCode::SERVICE_UNAVAILABLE)
        };
    }
    let parent = dest.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let temp = temp_name(parent)?;
    let mut from = std::fs::File::open(source).map_err(unavailable)?;
    let mut out = create_private_file(&temp)?;
    // Owner-side Windows backups/restores never write an unencrypted raw
    // copy, even if an explicit path lost its EFS inheritance policy.
    require_owner_encryption(parent)?;
    require_owner_encryption(&temp)?;
    let copied =
        std::io::copy(&mut std::io::Read::take(&mut from, n + 1), &mut out).map_err(unavailable)?;
    out.sync_all().map_err(unavailable)?;
    drop(out);
    if copied != n || digest_file(&temp)? != expected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let publish = std::fs::hard_link(&temp, dest).map_err(unavailable);
    std::fs::remove_file(&temp).map_err(unavailable)?;
    publish?;
    sync_dir(parent)
}
fn read_bundle(dir: &Path) -> R<Bundle> {
    let d = gate::private_root(dir)?;
    let m: Bundle =
        serde_json::from_slice(&gate::capped_read(&d.join("manifest.json"), MAX_MANIFEST)?)
            .map_err(unavailable)?;
    validate_manifest(&m)?;
    Ok(m)
}
fn raw_sidecars(path: &Path, refuse: bool) -> R<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        let side = PathBuf::from(name);
        match std::fs::symlink_metadata(&side) {
            Ok(_) => {
                gate::regular(&side)?;
                require_owner_encryption(&side)?;
                if refuse {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(unavailable(e)),
        }
    }
    Ok(())
}
fn verify_database(path: &Path, expected: [u8; 32], size: u64, id: i64) -> R<Connection> {
    bounded_regular(path, Some(size))?;
    raw_sidecars(path, true)?;
    // Compact VACUUM INTO snapshots must be clean rollback-mode databases.
    // Refuse WAL-format headers before SQLite can create any auxiliary files.
    require_compact_header(path)?;
    if digest_file(path)? != expected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let db = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(unavailable)?;
    memory_temp_store(&db)?;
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
    raw_sidecars(path, true)?;
    if digest_file(path)? != expected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(db)
}
fn verify_bundle_files(dir: &Path, m: &Bundle) -> R<()> {
    validate_manifest(m)?;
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
    match (erase::snapshot_state(&st, &rg)?, &m.erasure) {
        (None, None) if m.erasure_disposition.is_none() => {}
        (Some(p), Some(req)) if p.matches(req) && p.outcome() == m.erasure_disposition => {}
        _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
    }
    pilot_registry_state(&rg)?;
    rights::privacy_floor(&rg)?;
    receipt_guard_state(&st)?;
    let (store, cursor, last_digest): ([u8; 16], i64, Option<Vec<u8>>) = st
        .query_row(
            "SELECT store_id,closed_through,last_digest FROM archive_control",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(unavailable)?;
    let expected_digest = m
        .archive_chain
        .iter()
        .find(|c| c.through == m.stage_cursor)
        .map(|c| c.sha256.as_str());
    if last_digest.as_ref().map(|d| hex_string(d)).as_deref() != expected_digest {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let rstore: [u8; 16] = rg
        .query_row("SELECT store_id FROM registry_control", [], |r| r.get(0))
        .map_err(unavailable)?;
    let stage_seq: i64 = st
        .query_row("SELECT seq FROM continuity", [], |r| r.get(0))
        .map_err(unavailable)?;
    let fault: i64 = st
        .query_row("SELECT fault FROM retention_fault WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(unavailable)?;
    if fault != 0 || has_overdue_candidates(&st, m.started_ms.div_euclid(DAY))? {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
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
    let terminal = erase::snapshot_state(&st, &rg)?;
    let erasure = terminal.as_ref().map(|p| p.request(lineage));
    let erasure_disposition = terminal.as_ref().and_then(|p| p.outcome());
    if let Some(req) = &erasure {
        if !prior.as_ref().is_some_and(|v| req.matches_base(v)) || pending_archive(&st)?.is_some() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        // Never create a new copy while an earlier raw export still exists.
        require_clean_exports(root)?;
    }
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
    if expired || expired_registry || maintenance < today - 1 || has_overdue_candidates(&st, today)?
    {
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
    let marker = PendingMarker {
        version: 1,
        store_id: hex_string(&lineage),
        serial: prior.as_ref().map_or(1, |r| r.receipt.serial + 1),
        started_ms: now,
        expires_ms: now.saturating_add(FRESH),
        new_chunk: new.clone(),
    };
    private_new_dir(dest)?;
    record_marker(dest, &marker)?;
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
        erasure,
        erasure_disposition,
    };
    require_marker(dest, &manifest)?;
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
    require_owner_encryption(&dir)?;
    require_owner_encryption(&dir.join("signing.pk8"))?;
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
    require_owner_encryption(dir.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)?;
    private_new_dir(dir)?;
    require_owner_encryption(dir)?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(unavailable)?;
    let parsed = Ed25519KeyPair::from_pkcs8(key.as_ref()).map_err(unavailable)?;
    fresh_file(&dir.join("signing.pk8"), key.as_ref())?;
    require_owner_encryption(&dir.join("signing.pk8"))?;
    fresh_file(
        &dir.join("ledger.pub"),
        hex_string(parsed.public_key().as_ref()).as_bytes(),
    )
}
pub(crate) fn run_vault_init(vault: &Path, keydir: &Path) -> R<()> {
    let key = read_key(keydir)?;
    require_owner_encryption(vault.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)?;
    private_new_dir(vault)?;
    require_owner_encryption(vault)?;
    for d in ["archives", "receipts", "snapshots", "incoming"] {
        private_new_dir(&vault.join(d))?;
        require_owner_encryption(&vault.join(d))?;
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
const ANCHOR_STATE: &str = "anchor.state.json";
const ANCHOR_BINDING: &str = "anchor.genesis.json";
fn sign_anchor(state: &AnchorState, key: &Ed25519KeyPair) -> R<Vec<u8>> {
    let payload = serde_json::to_string(state).map_err(unavailable)?;
    let bytes = serde_json::to_vec(&Envelope {
        signature: hex_string(key.sign(&gate::anchor_message(&payload)).as_ref()),
        payload,
    })
    .map_err(unavailable)?;
    if bytes.len() > MAX_ANCHOR {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(bytes)
}
fn read_anchor(path: &Path, public: [u8; 32], now: i64) -> R<(AnchorState, Option<Verified>)> {
    gate::verify_anchor_state(&gate::capped_read(path, MAX_ANCHOR)?, public, now, false)
}
fn separate_roots(a: &Path, b: &Path) -> R<()> {
    if a.starts_with(b) || b.starts_with(a) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn acquire_anchor(vault: &Path, anchor: &Path) -> R<std::fs::File> {
    let v = gate::private_root(vault)?;
    let a = gate::private_root(anchor)?;
    require_owner_encryption(&v)?;
    require_owner_encryption(&a)?;
    require_owner_encryption(&a.join(ANCHOR_STATE))?;
    separate_roots(&v, &a)?;
    let path = a.join("anchor.lock");
    gate::regular(&path)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(unavailable)?;
    file.try_lock().map_err(unavailable)?;
    Ok(file)
}
fn bound_anchor(
    vault: &Path,
    anchor: &Path,
    public: [u8; 32],
    now: i64,
) -> R<(AnchorState, Option<Verified>)> {
    require_owner_encryption(&vault.join(ANCHOR_BINDING))?;
    require_owner_encryption(&anchor.join(ANCHOR_STATE))?;
    let (binding, head) = read_anchor(&vault.join(ANCHOR_BINDING), public, now)?;
    if head.is_some() || binding.erasure.is_some() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let (state, head) = read_anchor(&anchor.join(ANCHOR_STATE), public, now)?;
    if state.anchor_id != binding.anchor_id {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok((state, head))
}
fn anchor_init_inner(
    anchor: &Path,
    vault: &Path,
    keydir: &Path,
    key: &Ed25519KeyPair,
    now: i64,
) -> R<()> {
    if !anchor.is_absolute() || anchor.exists() || anchor.file_name().is_none() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let vault_root = gate::private_root(vault)?;
    let key_root = gate::private_root(keydir)?;
    let parent = gate::private_root(anchor.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)?;
    require_owner_encryption(&parent)?;
    require_owner_encryption(&vault_root)?;
    let target = parent.join(anchor.file_name().ok_or(StatusCode::SERVICE_UNAVAILABLE)?);
    separate_roots(&target, &vault_root)?;
    separate_roots(&target, &key_root)?;
    let _vault_guard = acquire_vault(vault)?;
    let public: [u8; 32] = key.public_key().as_ref().try_into().map_err(unavailable)?;
    if verify_vault_history(vault, public, now)?.is_some() || vault.join(ANCHOR_BINDING).exists() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut id = [0u8; 16];
    SystemRandom::new().fill(&mut id).map_err(unavailable)?;
    let state = AnchorState {
        version: 1,
        public_key: hex_string(&public),
        anchor_id: hex_string(&id),
        receipt: None,
        erasure: None,
    };
    let bytes = sign_anchor(&state, key)?;
    private_new_dir(&target)?;
    require_owner_encryption(&target)?;
    fresh_file(&target.join("anchor.lock"), b"")?;
    fresh_file(&target.join(ANCHOR_STATE), &bytes)?;
    fresh_file(&vault.join(ANCHOR_BINDING), &bytes)?;
    bound_anchor(vault, &target, public, now)?;
    Ok(())
}
pub(crate) fn run_anchor_init(anchor: &Path, vault: &Path, keydir: &Path) -> R<()> {
    let now = crate::now_ms();
    anchor_init_inner(anchor, vault, keydir, &read_key(keydir)?, now)?;
    let (state, _) = bound_anchor(vault, anchor, vault_public(vault)?, now)?;
    println!("{}", json!({"anchor_id":state.anchor_id}));
    Ok(())
}
fn anchor_matches(head: Option<&Verified>, prior: Option<&Verified>) -> bool {
    match (head, prior) {
        (None, None) => true,
        (Some(a), Some(b)) => a.receipt.serial == b.receipt.serial && a.digest == b.digest,
        _ => false,
    }
}
fn anchor_progress(head: Option<&Verified>, prior: Option<&Verified>, m: &Bundle) -> R<()> {
    if anchor_matches(head, prior) {
        return Ok(());
    }
    // Only the exact just-signed bundle may repair a crash between atomic
    // immutable receipt publication and external anchor update. Never
    // adopt an arbitrary higher or older vault head, even if signed.
    let p = prior.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let next = head.map_or(1, |a| a.receipt.serial + 1);
    let prev = head.map(|a| hex_string(&a.digest));
    if p.receipt.serial != next
        || p.receipt.previous_receipt_sha256 != prev
        || head.is_some_and(|a| a.store != p.store)
        || !verify_receipt_bundle(&p.receipt, m)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn receipt_path(vault: &Path, serial: i64) -> PathBuf {
    vault.join("receipts").join(format!("{serial}.json"))
}
fn snapshot_path(vault: &Path, serial: i64) -> PathBuf {
    vault.join("snapshots").join(serial.to_string())
}
fn verify_receipt_history(vault: &Path, public: [u8; 32], now: i64) -> R<Option<Verified>> {
    if vault_public(vault)? != public {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    for d in ["archives", "receipts", "snapshots", "incoming"] {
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
        let name_str = name.to_str().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        // A crash before publishing a receipt can leave only an unlinked temp.
        if temp_filename(name_str) {
            continue;
        }
        let n = name
            .to_str()
            .and_then(|x| x.strip_suffix(".json"))
            .and_then(|x| x.parse::<i64>().ok())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if n <= 0 || n > 100000 || name_str != format!("{n}.json") {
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
    if last.receipt.serial != last_serial {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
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
    for serial in 1..=last_serial {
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
    Ok(Some(last))
}
fn verify_vault_history(vault: &Path, public: [u8; 32], now: i64) -> R<Option<Verified>> {
    let Some(last) = verify_receipt_history(vault, public, now)? else {
        return Ok(None);
    };
    // Verify every immutable chunk in the trusted complete external history.
    for c in &last.receipt.archive_chain {
        let path = vault.join("archives").join(archive_name(c));
        bounded_regular(&path, None)?;
        let proof = inspect_archive(&path)?;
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
fn authorize_erase_bundle(state: &AnchorState, head: Option<&Verified>, m: &Bundle) -> R<()> {
    match (&state.erasure, &m.erasure) {
        (Some(f), Some(req))
            if &f.request == req
                && m.erasure_disposition == Some(f.disposition)
                && f.held()
                && head.is_some_and(|v| req.matches_base(v)) =>
        {
            Ok(())
        }
        (Some(f), Some(req))
            if &f.request == req
                && m.erasure_disposition == Some(f.disposition)
                && !f.held()
                && head.is_some_and(|v| {
                    v.receipt.serial == m.serial
                        && f.completed_digest.as_deref() == Some(hex_string(&v.digest).as_str())
                        && verify_receipt_bundle(&v.receipt, m)
                }) =>
        {
            Ok(())
        }
        (Some(f), None) if f.held() => Err(StatusCode::SERVICE_UNAVAILABLE),
        (_, None) if m.erasure_disposition.is_none() => Ok(()),
        _ => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}
fn sign_anchored(
    bundle: &Path,
    vault: &Path,
    anchor: &Path,
    key: &Ed25519KeyPair,
    now: i64,
    protected: bool,
) -> R<Verified> {
    if !protected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let _anchor_guard = acquire_anchor(vault, anchor)?;
    let public: [u8; 32] = key.public_key().as_ref().try_into().map_err(unavailable)?;
    let (mut state, head) = bound_anchor(vault, anchor, public, now)?;
    let prior = verify_vault_history(vault, public, now)?;
    let m = read_bundle(bundle)?;
    authorize_erase_bundle(&state, head.as_ref(), &m)?;
    anchor_progress(head.as_ref(), prior.as_ref(), &m)?;
    let signed = sign_inner_impl(bundle, vault, key, now, protected, m.erasure.as_ref())?;
    // No acknowledgement until the separate authenticated anchor has the
    // exact receipt. On crash the immutable vault head is at most one ahead.
    let bytes = gate::capped_read(&receipt_path(vault, signed.receipt.serial), MAX_MANIFEST)?;
    if gate::verify_envelope_mode(&bytes, public, now, false)?.digest != signed.digest {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    state.receipt = Some(String::from_utf8(bytes).map_err(unavailable)?);
    if let Some(req) = &m.erasure {
        let f = state
            .erasure
            .as_mut()
            .filter(|f| &f.request == req)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        // sign_inner_impl proved all pre-erase raw copies in protected owner
        // namespaces are absent and the exact redacted snapshot is verified.
        f.completed_digest = Some(hex_string(&signed.digest));
    }
    let anchored = sign_anchor(&state, key)?;
    atomic_replace(&anchor.join(ANCHOR_STATE), &anchored)?;
    let (_, actual) = bound_anchor(vault, anchor, public, now)?;
    if !anchor_matches(actual.as_ref(), Some(&signed)) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Publish the transport-ready pointer only after the external anchor
    // durably acknowledges this exact immutable receipt.
    atomic_replace(&vault.join("latest.anchored.json"), &anchored)?;
    atomic_replace(
        &vault.join("latest.receipt.json"),
        state
            .receipt
            .as_ref()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
            .as_bytes(),
    )?;
    Ok(signed)
}
fn temp_filename(name: &str) -> bool {
    name.strip_prefix(".pending-")
        .is_some_and(|n| hex::<16>(n).is_some())
}
fn fresh_raw_dir(dir: &Path, m: &PendingMarker) -> R<PathBuf> {
    let d = ensure_dir(dir)?;
    require_owner_encryption(&d)?;
    record_marker(&d, m)?;
    Ok(d)
}
fn write_manifest(dir: &Path, m: &Bundle) -> R<()> {
    let p = dir.join("manifest.json");
    let bytes = serde_json::to_vec(m).map_err(unavailable)?;
    if p.exists() {
        if gate::capped_read(&p, MAX_MANIFEST)? != bytes {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else {
        fresh_file(&p, &bytes)?;
    }
    Ok(())
}
fn verified_snapshot(vault: &Path, m: &Bundle) -> R<()> {
    let snap = snapshot_path(vault, m.serial);
    require_owner_encryption(&snap)?;
    require_owner_encryption(&snap.join("stage.db"))?;
    require_owner_encryption(&snap.join("activity.db"))?;
    let saved = read_bundle(&snap)?;
    require_marker(&snap, &saved)?;
    if serde_json::to_vec(&saved).map_err(unavailable)?
        != serde_json::to_vec(m).map_err(unavailable)?
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    verify_bundle_files(&snap, m)
}
fn prospective(m: &Bundle, prior: Option<&Verified>, now: i64) -> R<()> {
    validate_manifest(m)?;
    if prior.map_or(1, |x| x.receipt.serial + 1) != m.serial
        || prior.map(|x| hex_string(&x.digest)) != m.previous_receipt_sha256
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let old_chain = prior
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
    if let Some(p) = prior {
        let r = &p.receipt;
        if m.store_id != r.store_id
            || m.started_ms < r.snapshot_started_ms
            || now < r.verified_ms
            || m.sealed_through < r.sealed_through
            || m.stage_seq < r.stage_seq
            || m.registry_seq < r.registry_seq
            || m.stage_cursor != r.archive_cursor
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ok(())
}
#[cfg(test)]
fn sign_inner(
    bundle: &Path,
    vault: &Path,
    key: &Ed25519KeyPair,
    now: i64,
    protected: bool,
) -> R<Verified> {
    sign_inner_impl(bundle, vault, key, now, protected, None)
}
fn sign_inner_impl(
    bundle: &Path,
    vault: &Path,
    key: &Ed25519KeyPair,
    now: i64,
    protected: bool,
    authorized_erasure: Option<&erase::EraseRequest>,
) -> R<Verified> {
    if !protected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let public: [u8; 32] = key.public_key().as_ref().try_into().map_err(unavailable)?;
    let _guard = acquire_vault(vault)?;
    gc_vault_inner(vault, public, now)?;
    let m = read_bundle(bundle)?;
    require_marker(bundle, &m)?;
    require_owner_encryption(bundle)?;
    require_owner_encryption(&bundle.join("stage.db"))?;
    require_owner_encryption(&bundle.join("activity.db"))?;
    if now < m.started_ms || now > m.started_ms.saturating_add(FRESH) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if m.erasure.as_ref() != authorized_erasure {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if m.erasure.is_some() {
        require_no_prior_owner_raw(vault, bundle, &m)?;
    }
    verify_bundle_files(bundle, &m)?;
    let prior = verify_vault_history(vault, public, now)?;
    if let Some(p) = &prior
        && p.receipt.serial == m.serial
        && verify_receipt_bundle(&p.receipt, &m)
    {
        // Reissue only while the independently verified paired raw snapshot actually exists.
        verified_snapshot(vault, &m)?;
        return Ok(p.clone());
    }
    prospective(&m, prior.as_ref(), now)?;
    // Validate the prospective signed receipt *before* any immutable archive,
    // snapshot or authority publication. No malformed newer receipt can poison history.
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
    gate::verify_envelope(&bytes, public, now)?;
    if let Some(c) = &m.new_chunk {
        let source = bundle.join(archive_name(c));
        require_owner_encryption(&source)?;
        bounded_regular(&source, None)?;
        let p = inspect_archive(&source)?;
        if hex_string(&p.store) != m.store_id
            || p.first != c.first
            || p.through != c.through
            || hex_string(&p.digest) != c.sha256
            || hex_string(&p.logical) != c.logical_sha256
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        // This is identifier-free archive only, not a second raw snapshot.
        copy_verified(
            &source,
            &vault.join("archives").join(archive_name(c)),
            p.digest,
        )?;
    }
    let snap = fresh_raw_dir(&snapshot_path(vault, m.serial), &marker_for(&m))?;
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
    write_manifest(&snap, &m)?;
    verified_snapshot(vault, &m)?;
    fresh_file(&receipt_path(vault, m.serial), &bytes)?;
    verify_vault_history(vault, public, now)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)
}
fn raw_cleanup(dir: &Path, m: &PendingMarker) -> R<()> {
    clean_raw(dir, Some(m), false)
}
fn clean_raw(dir: &Path, m: Option<&PendingMarker>, restore: bool) -> R<()> {
    let d = gate::private_root(dir)?;
    let mut names = vec![
        "stage.db".to_owned(),
        "activity.db".to_owned(),
        "manifest.json".to_owned(),
    ];
    if let Some(c) = m.and_then(|m| m.new_chunk.as_ref()) {
        names.push(archive_name(c));
    }
    if restore {
        names.extend(
            ["writer.lock", "ledger.pub", "receipt.json"]
                .into_iter()
                .map(str::to_owned),
        );
    }
    let archive_cleanup = (|| -> R<()> {
        if !restore {
            return Ok(());
        }
        let archive = d.join("archives");
        if archive.exists() {
            let archive = raw_child(&d, &archive)?;
            if let Some(c) = m.and_then(|m| m.new_chunk.as_ref()) {
                let path = archive.join(archive_name(c));
                if path.exists() {
                    gate::regular(&path)?;
                    std::fs::remove_file(path).map_err(unavailable)?;
                }
            }
            if std::fs::read_dir(&archive)
                .map_err(unavailable)?
                .next()
                .is_some()
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            std::fs::remove_dir(&archive).map_err(unavailable)?;
        }
        Ok(())
    })();
    // A power loss during VACUUM INTO may leave SQLite's exact sidecars.
    for base in ["stage.db", "activity.db"] {
        for suffix in ["-wal", "-shm", "-journal"] {
            names.push(format!("{base}{suffix}"));
        }
    }
    let mut unknown = false;
    let mut files = Vec::new();
    for e in std::fs::read_dir(&d).map_err(unavailable)? {
        let e = e.map_err(unavailable)?;
        let name = e
            .file_name()
            .to_str()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
            .to_owned();
        if !e.file_type().map_err(unavailable)?.is_file()
            || !(name == MARKER || names.contains(&name) || temp_filename(&name))
        {
            unknown = true;
            continue;
        }
        if name != MARKER {
            files.push(e.path());
        }
    }
    for p in files {
        std::fs::remove_file(p).map_err(unavailable)?;
    }
    sync_dir(&d)?;
    if unknown || m.is_none() || archive_cleanup.is_err() {
        // With missing/invalid expiry proof, known temporary raw files are
        // discarded immediately. Preserve the suspicious marker/unknown
        // entries and alarm. No authority may reuse this untrusted copy.
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Marker survives interrupted cleanup; it is removed only after all known raw files.
    std::fs::remove_file(d.join(MARKER)).map_err(unavailable)?;
    std::fs::remove_dir(&d).map_err(unavailable)?;
    sync_dir(d.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)
}
fn raw_child(parent: &Path, path: &Path) -> R<PathBuf> {
    let p = gate::private_root(path)?;
    if p.parent() != Some(parent) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(p)
}
// A signed, active erase hold authorizes invalidating only positively identified
// pre-redaction temporary raw copies. Use the existing marker-bound, nonrecursive
// cleanup; never traverse arbitrary paths or touch immutable archive/receipt roots.
fn purge_manifested_raw(
    parent: &Path,
    req: &erase::EraseRequest,
    export: bool,
    upper: i64,
) -> R<()> {
    let root = gate::private_root(parent)?;
    let mut bad = false;
    for item in std::fs::read_dir(&root).map_err(unavailable)? {
        let e = item.map_err(unavailable)?;
        let name = e
            .file_name()
            .to_str()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
            .to_owned();
        if export && !name.starts_with("export-") {
            continue;
        }
        let result = (|| -> R<()> {
            let d = raw_child(&root, &e.path())?;
            let m = read_marker(&d)?;
            if m.store_id != req.store_id
                || m.serial > upper
                || (!export && name != m.serial.to_string())
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            raw_cleanup(&d, &m)
        })();
        if result.is_err() {
            bad = true;
        }
    }
    if bad {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    } else {
        Ok(())
    }
}
pub(super) fn purge_source_old(store: &PilotStore, req: &erase::EraseRequest) -> R<()> {
    purge_manifested_raw(store.root(), req, true, req.base_serial + 1)
}
fn require_clean_exports(root: &Path) -> R<()> {
    let root = gate::private_root(root)?;
    for item in std::fs::read_dir(root).map_err(unavailable)? {
        if item
            .map_err(unavailable)?
            .file_name()
            .to_string_lossy()
            .starts_with("export-")
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ok(())
}
fn require_no_prior_owner_raw(vault: &Path, bundle: &Path, m: &Bundle) -> R<()> {
    let incoming = gate::private_root(&vault.join("incoming"))?;
    let actual = raw_child(&incoming, bundle)?;
    if actual.file_name().and_then(|n| n.to_str()) != Some(m.serial.to_string().as_str()) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    for parent in [incoming, gate::private_root(&vault.join("snapshots"))?] {
        for e in std::fs::read_dir(&parent).map_err(unavailable)? {
            let e = e.map_err(unavailable)?;
            let child = raw_child(&parent, &e.path())?;
            if child.file_name().and_then(|n| n.to_str()) != Some(m.serial.to_string().as_str()) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            require_marker(&child, m)?;
        }
    }
    Ok(())
}
fn hold_inner(
    req: &erase::EraseRequest,
    vault: &Path,
    anchor: &Path,
    out: &Path,
    key: &Ed25519KeyPair,
    now: i64,
    protected: bool,
) -> R<()> {
    if !protected || !req.valid() || !out.is_absolute() || out.exists() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let parent = gate::private_root(out.parent().ok_or(StatusCode::BAD_REQUEST)?)?;
    require_owner_encryption(&parent)?;
    let _a = acquire_anchor(vault, anchor)?;
    let _v = acquire_vault(vault)?;
    let public: [u8; 32] = key.public_key().as_ref().try_into().map_err(unavailable)?;
    let (mut state, head) = bound_anchor(vault, anchor, public, now)?;
    let latest = verify_vault_history(vault, public, now)?;
    if !anchor_matches(head.as_ref(), latest.as_ref())
        || !head.as_ref().is_some_and(|v| req.matches_base(v))
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    match &state.erasure {
        Some(f) if f.held() && (&f.request != req || !f.disposition.successful()) => {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        _ => {}
    }
    state.erasure = Some(erase::EraseFence {
        request: req.clone(),
        disposition: erase::EraseDisposition::Erased,
        completed_digest: None,
    });
    let bytes = sign_anchor(&state, key)?;
    // First durable independent fence: even total VPS loss cannot restore
    // the previous raw pair once a hold has been issued.
    atomic_replace(&anchor.join(ANCHOR_STATE), &bytes)?;
    let (actual, actual_head) = bound_anchor(vault, anchor, public, now)?;
    if actual.erasure != state.erasure || !anchor_matches(head.as_ref(), actual_head.as_ref()) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    atomic_replace(&vault.join("latest.anchored.json"), &bytes)?;
    // Existing expiry is always available as fallback. An unknown/invalid
    // artifact refuses to issue a permit until the private namespace is safe.
    gc_vault_raw(vault, now)?;
    purge_manifested_raw(&vault.join("snapshots"), req, false, req.base_serial)?;
    purge_manifested_raw(&vault.join("incoming"), req, false, req.base_serial + 1)?;
    fresh_file(out, &bytes)?;
    require_owner_encryption(out)
}
pub(crate) fn run_erase_hold(
    vault: &Path,
    anchor: &Path,
    keydir: &Path,
    request: &Path,
    out: &Path,
) -> R<()> {
    if std::env::var("APP_V3_ERASURE_OPERATOR_ENABLED").as_deref() != Ok("1") {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    require_owner_encryption(request)?;
    let req: erase::EraseRequest =
        serde_json::from_slice(&gate::capped_read(request, 4096)?).map_err(unavailable)?;
    let key = read_key(keydir)?;
    let protected = std::env::var("APP_V3_VAULT_PROTECTED").as_deref() == Ok("1");
    hold_inner(&req, vault, anchor, out, &key, crate::now_ms(), protected)?;
    println!(
        "{}",
        json!({"state":"independent_restore_hold","case_id":req.operation})
    );
    Ok(())
}
fn indeterminate_hold_inner(
    vault: &Path,
    anchor: &Path,
    out: &Path,
    key: &Ed25519KeyPair,
    decision: (&str, erase::EraseDisposition),
    now: i64,
    protected: bool,
) -> R<()> {
    let (op, reason) = decision;
    if !protected
        || reason.successful()
        || hex::<16>(op).is_none()
        || !out.is_absolute()
        || out.exists()
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let parent = gate::private_root(out.parent().ok_or(StatusCode::BAD_REQUEST)?)?;
    require_owner_encryption(&parent)?;
    let _a = acquire_anchor(vault, anchor)?;
    let _v = acquire_vault(vault)?;
    let public: [u8; 32] = key.public_key().as_ref().try_into().map_err(unavailable)?;
    let (mut state, head) = bound_anchor(vault, anchor, public, now)?;
    let latest = verify_vault_history(vault, public, now)?;
    let fence = state
        .erasure
        .as_mut()
        .filter(|f| f.held() && f.request.operation == op)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if !anchor_matches(head.as_ref(), latest.as_ref())
        || !head.as_ref().is_some_and(|v| fence.request.matches_base(v))
        || (fence.disposition == erase::EraseDisposition::CaseExpired
            && reason != erase::EraseDisposition::CaseExpired)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Explicit, independently signed owner disposition. It cannot certify
    // erasure and never reopens an old snapshot or advances the original head.
    let req = fence.request.clone();
    fence.disposition = reason;
    let bytes = sign_anchor(&state, key)?;
    atomic_replace(&anchor.join(ANCHOR_STATE), &bytes)?;
    let (actual, actual_head) = bound_anchor(vault, anchor, public, now)?;
    if actual.erasure != state.erasure || !anchor_matches(head.as_ref(), actual_head.as_ref()) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    atomic_replace(&vault.join("latest.anchored.json"), &bytes)?;
    gc_vault_raw(vault, now)?;
    purge_manifested_raw(&vault.join("snapshots"), &req, false, req.base_serial)?;
    purge_manifested_raw(&vault.join("incoming"), &req, false, req.base_serial + 1)?;
    fresh_file(out, &bytes)?;
    require_owner_encryption(out)
}
pub(crate) fn run_erase_indeterminate(
    vault: &Path,
    anchor: &Path,
    keydir: &Path,
    case: &str,
    reason: &str,
    out: &Path,
) -> R<()> {
    if std::env::var("APP_V3_ERASURE_OPERATOR_ENABLED").as_deref() != Ok("1") {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let reason = match reason {
        "case_expired" => erase::EraseDisposition::CaseExpired,
        "linkage_expired" => erase::EraseDisposition::LinkageExpired,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let key = read_key(keydir)?;
    let protected = std::env::var("APP_V3_VAULT_PROTECTED").as_deref() == Ok("1");
    indeterminate_hold_inner(
        vault,
        anchor,
        out,
        &key,
        (case, reason),
        crate::now_ms(),
        protected,
    )?;
    println!(
        "{}",
        json!({"state":"independent_indeterminate_hold","case_id":case,"disposition":reason})
    );
    Ok(())
}
fn gc_raw_parent(parent: &Path, now: i64, export: bool) -> R<()> {
    let root = gate::private_root(parent)?;
    let mut bad = false;
    for item in std::fs::read_dir(&root).map_err(unavailable)? {
        let e = item.map_err(unavailable)?;
        let name = e
            .file_name()
            .to_str()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
            .to_owned();
        if export && !name.starts_with("export-") {
            continue;
        }
        let result = (|| -> R<()> {
            let d = raw_child(&root, &e.path())?;
            if !export
                && !name
                    .parse::<i64>()
                    .ok()
                    .is_some_and(|n| (1..=100000).contains(&n) && n.to_string() == name)
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            if !d.join(MARKER).exists() {
                // Marker-first guarantees no raw bytes before this point. Only an
                // empty interrupted directory or private marker temp can be reclaimed.
                let items = std::fs::read_dir(&d)
                    .map_err(unavailable)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(unavailable)?;
                if items.is_empty() {
                    std::fs::remove_dir(&d).map_err(unavailable)?;
                    return sync_dir(&root);
                }
                if items.iter().all(|e| {
                    e.file_type().is_ok_and(|t| t.is_file())
                        && e.file_name().to_str().is_some_and(temp_filename)
                }) {
                    for e in items {
                        let modified = e
                            .metadata()
                            .and_then(|m| m.modified())
                            .map_err(unavailable)?
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_err(unavailable)?
                            .as_millis() as i64;
                        if now.saturating_sub(modified) <= FRESH {
                            return Ok(());
                        }
                        std::fs::remove_file(e.path()).map_err(unavailable)?;
                    }
                    std::fs::remove_dir(&d).map_err(unavailable)?;
                    return sync_dir(&root);
                }
                return clean_raw(&d, None, false);
            }
            let m = match read_marker(&d) {
                Ok(m) => m,
                Err(_) => return clean_raw(&d, None, false),
            };
            if !export && name != m.serial.to_string() {
                return clean_raw(&d, None, false);
            }
            if now > m.expires_ms {
                raw_cleanup(&d, &m)?;
            }
            Ok(())
        })();
        if result.is_err() {
            bad = true;
        }
    }
    if bad {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    } else {
        Ok(())
    }
}
pub(super) fn gc_exports(root: &Path, now: i64) -> R<()> {
    gc_raw_parent(root, now, true)
}
fn gc_vault_raw(vault: &Path, now: i64) -> R<()> {
    let a = gc_raw_parent(&vault.join("snapshots"), now, false);
    let b = gc_raw_parent(&vault.join("incoming"), now, false);
    a?;
    b
}
fn gc_vault_inner(vault: &Path, public: [u8; 32], now: i64) -> R<()> {
    // Privacy expiry is independent of receipt/aggregate availability. Attempt
    // both designated raw parents even if another directory/authority is corrupt.
    let raw = gc_vault_raw(vault, now);
    let authority = verify_vault_history(vault, public, now);
    raw?;
    authority?;
    Ok(())
}
fn import_inner(store: &PilotStore, receipt_file: &Path, now: i64) -> R<()> {
    let _lease = store.acquire()?;
    let bytes = gate::capped_read(receipt_file, MAX_ANCHOR)?;
    let (anchor, v) = store.verify_anchor_transport(&bytes, now, true)?;
    let v = v.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if anchor.erasure.as_ref().is_some_and(|f| f.held()) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut st = local_open(&store.stage())?;
    let mut rg = local_open(&store.registry())?;
    erase::validate_finish(&st, &rg, &anchor, &v)?;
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
    erase::finish_pair(&mut st, &mut rg, &anchor, &v)?;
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
pub(crate) fn run_vault_incoming(vault: &Path, anchor: &Path, manifest: &Path) -> R<()> {
    let _anchor_guard = acquire_anchor(vault, anchor)?;
    let _guard = acquire_vault(vault)?;
    let now = crate::now_ms();
    gc_vault_inner(vault, vault_public(vault)?, now)?;
    require_owner_encryption(manifest)?;
    let m: Bundle =
        serde_json::from_slice(&gate::capped_read(manifest, MAX_MANIFEST)?).map_err(unavailable)?;
    validate_manifest(&m)?;
    if now < m.started_ms || now > m.started_ms.saturating_add(FRESH) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let public = vault_public(vault)?;
    let (state, head) = bound_anchor(vault, anchor, public, now)?;
    let prior = verify_vault_history(vault, public, now)?;
    authorize_erase_bundle(&state, head.as_ref(), &m)?;
    anchor_progress(head.as_ref(), prior.as_ref(), &m)?;
    if !prior
        .as_ref()
        .is_some_and(|p| p.receipt.serial == m.serial && verify_receipt_bundle(&p.receipt, &m))
    {
        prospective(&m, prior.as_ref(), now)?;
    }
    let dest = fresh_raw_dir(
        &vault.join("incoming").join(m.serial.to_string()),
        &marker_for(&m),
    )?;
    write_manifest(&dest, &m)?;
    // Reserve verified empty encrypted files before transfer. A partial
    // copy has its own marked expiry and can never be signed incomplete.
    let mut names = vec!["stage.db".to_owned(), "activity.db".to_owned()];
    if let Some(c) = &m.new_chunk {
        names.push(archive_name(c));
    }
    for name in names {
        let path = dest.join(name);
        if !path.exists() {
            let out = create_private_file(&path)?;
            require_owner_encryption(&path)?;
            out.sync_all().map_err(unavailable)?;
        } else {
            gate::regular(&path)?;
            require_owner_encryption(&path)?;
        }
    }
    sync_dir(&dest)?;
    println!(
        "{}",
        json!({"incoming_serial":m.serial,"expires_ms":m.started_ms+FRESH})
    );
    Ok(())
}
pub(crate) fn run_offhost_sign(bundle: &Path, vault: &Path, anchor: &Path, keydir: &Path) -> R<()> {
    let incoming = gate::private_root(&vault.join("incoming"))?;
    let bundle = raw_child(&incoming, bundle)?;
    let m = read_bundle(&bundle)?;
    if bundle.file_name().and_then(|n| n.to_str()) != Some(m.serial.to_string().as_str()) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let key = read_key(keydir)?;
    let protected = std::env::var("APP_V3_VAULT_PROTECTED").as_deref() == Ok("1");
    let r = sign_anchored(&bundle, vault, anchor, &key, crate::now_ms(), protected)?;
    println!(
        "{}",
        json!({"verified_serial":r.receipt.serial,"archive_cursor":r.receipt.archive_cursor,"temporary_snapshot_expires_ms":r.receipt.snapshot_expires_ms,"erasure_disposition":m.erasure_disposition})
    );
    Ok(())
}
pub(crate) fn run_import_receipt(root: &Path, path: &Path) -> R<()> {
    import_inner(&PilotStore::open(root)?, path, crate::now_ms())
}
pub(crate) fn run_vault_gc(vault: &Path) -> R<()> {
    let _guard = acquire_vault(vault)?;
    let now = crate::now_ms();
    let raw = gc_vault_raw(vault, now);
    let authority = vault_public(vault).and_then(|public| verify_vault_history(vault, public, now));
    raw?;
    authority?;
    Ok(())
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
    let m = read_marker(&p)?;
    let now = crate::now_ms();
    if now <= m.expires_ms {
        let ack = store
            .historical_receipt(now)?
            .is_some_and(|r| r.receipt.serial >= m.serial && r.receipt.store_id == m.store_id);
        if !ack {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    raw_cleanup(&p, &m)
}
fn acquire_restore_parent(parent: &Path) -> R<std::fs::File> {
    let parent = gate::private_root(parent)?;
    let path = parent.join("restore.lock");
    if !path.exists() {
        fresh_file(&path, b"")?;
    }
    gate::regular(&path)?;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(unavailable)?;
    f.try_lock().map_err(unavailable)?;
    Ok(f)
}
fn restore_filename(name: &str) -> bool {
    name.strip_prefix("restore-pending-")
        .is_some_and(|n| hex::<16>(n).is_some())
}
fn gc_restore_parent(parent: &Path, now: i64) -> R<()> {
    let parent = gate::private_root(parent)?;
    let mut bad = false;
    for e in std::fs::read_dir(&parent).map_err(unavailable)? {
        let e = e.map_err(unavailable)?;
        if !e.file_name().to_str().is_some_and(restore_filename) {
            continue;
        }
        let result = (|| -> R<()> {
            let d = raw_child(&parent, &e.path())?;
            let m = match read_marker(&d) {
                Ok(m) => m,
                Err(_) => {
                    let entries = std::fs::read_dir(&d)
                        .map_err(unavailable)?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(unavailable)?;
                    if !d.join(MARKER).exists()
                        && entries.iter().all(|e| {
                            e.file_type().is_ok_and(|t| t.is_file())
                                && e.file_name().to_str().is_some_and(temp_filename)
                        })
                    {
                        for e in entries {
                            std::fs::remove_file(e.path()).map_err(unavailable)?;
                        }
                        std::fs::remove_dir(&d).map_err(unavailable)?;
                        return sync_dir(&parent);
                    }
                    return clean_raw(&d, None, true);
                }
            };
            if now > m.expires_ms {
                clean_raw(&d, Some(&m), true)?;
            }
            Ok(())
        })();
        if result.is_err() {
            bad = true;
        }
    }
    if bad {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    } else {
        Ok(())
    }
}
pub(crate) fn run_restore_gc(root: &Path) -> R<()> {
    // Only the dedicated private restore namespace and the explicitly named
    // target are eligible. No recursive deletion of arbitrary directories.
    let parent = gate::private_root(root.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)?;
    let _guard = acquire_restore_parent(&parent)?;
    let now = crate::now_ms();
    let pending = gc_restore_parent(&parent, now);
    let promoted = (|| -> R<()> {
        if root.exists() && root.join(MARKER).exists() {
            let d = raw_child(&parent, root)?;
            let m = match read_marker(&d) {
                Ok(m) => m,
                Err(_) => return clean_raw(&d, None, true),
            };
            if now > m.expires_ms {
                clean_raw(&d, Some(&m), true)?;
            }
        }
        Ok(())
    })();
    pending?;
    promoted
}
struct RestoreAuthority<'a> {
    expected: &'a Verified,
    anchor_id: [u8; 16],
    transport: &'a Path,
}
fn restore_inner(
    vault: &Path,
    root: &Path,
    public: [u8; 32],
    authority: RestoreAuthority<'_>,
    now: i64,
    test_mode: bool,
) -> R<()> {
    let RestoreAuthority {
        expected,
        anchor_id,
        transport,
    } = authority;
    let _guard = acquire_vault(vault)?;
    let latest =
        verify_vault_history(vault, public, now)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if !anchor_matches(Some(expected), Some(&latest)) || now > latest.receipt.snapshot_expires_ms {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let snap = snapshot_path(vault, latest.receipt.serial);
    let m = read_bundle(&snap)?;
    require_marker(&snap, &m)?;
    if !verify_receipt_bundle(&latest.receipt, &m) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    verified_snapshot(vault, &m)?;
    if !root.is_absolute() || root.exists() || root.file_name().is_none() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let parent = gate::private_root(root.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)?;
    require_owner_encryption(&parent)?;
    let _parent_guard = acquire_restore_parent(&parent)?;
    gc_restore_parent(&parent, now)?;
    if !test_mode {
        let archive_bytes = if let Some(c) = &m.new_chunk {
            bounded_regular(&vault.join("archives").join(archive_name(c)), None)?
        } else {
            0
        };
        gate::PilotStore::restore_volume(
            &parent,
            public,
            anchor_id,
            m.stage_bytes
                .saturating_add(m.activity_bytes)
                .saturating_add(archive_bytes),
        )?;
    }
    let mut nonce = [0u8; 16];
    SystemRandom::new().fill(&mut nonce).map_err(unavailable)?;
    let q = parent.join(format!("restore-pending-{}", hex_string(&nonce)));
    private_new_dir(&q)?;
    require_owner_encryption(&q)?;
    record_marker(&q, &marker_for(&m))?;
    fresh_file(&q.join("writer.lock"), b"")?;
    let registry = q.join("activity.db");
    let stage = q.join("stage.db");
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
    fresh_file(&q.join("ledger.pub"), hex_string(&public).as_bytes())?;
    let store = {
        #[cfg(test)]
        {
            if test_mode {
                PilotStore::open_for_test_with_anchor(&q, anchor_id)?
            } else {
                PilotStore::open(&q)?
            }
        }
        #[cfg(not(test))]
        {
            let _ = test_mode;
            PilotStore::open(&q)?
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
        raw_sidecars(&path, false)?;
        db.pragma_update(None, "secure_delete", "ON")
            .map_err(unavailable)?;
        checkpoint_secure(&db)?;
        raw_sidecars(&path, false)?;
    }
    import_inner(&store, transport, now)?;
    let _lease = store.acquire()?;
    let mut st = local_open(&store.stage())?;
    let rg = local_open(&store.registry())?;
    // Retention is recomputed at actual restore date, not the snapshot date.
    retention_pass(&mut st, &rg, now.div_euclid(DAY))?;
    restrict_recovered_pilot(&mut st, &rg, now)?;
    store.identity(&rg, &st)?;
    let (ss, rs) = store.continuity(&rg, &st)?;
    if ss < latest.receipt.stage_seq || rs < latest.receipt.registry_seq {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    store.postcheck()?;
    checkpoint_secure(&st)?;
    checkpoint_secure(&rg)?;
    raw_sidecars(&store.stage(), false)?;
    raw_sidecars(&store.registry(), false)?;
    drop(st);
    drop(rg);
    drop(_lease);
    drop(store);
    // Keep marker until *after* atomic same-volume promotion. If a power
    // loss lands between rename and marker removal, configured ingress
    // refuses the marked target and the explicit restore-GC sees it.
    if root.exists() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    sync_dir(&q)?;
    std::fs::rename(&q, root).map_err(unavailable)?;
    sync_dir(&parent)?;
    std::fs::remove_file(root.join(MARKER)).map_err(unavailable)?;
    sync_dir(root)?;
    Ok(())
}
fn restore_anchored(
    vault: &Path,
    anchor: &Path,
    root: &Path,
    public: [u8; 32],
    now: i64,
    test_mode: bool,
) -> R<()> {
    let _anchor_guard = acquire_anchor(vault, anchor)?;
    let parent = gate::private_root(root.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)?;
    let target = parent.join(root.file_name().ok_or(StatusCode::SERVICE_UNAVAILABLE)?);
    separate_roots(&target, &gate::private_root(vault)?)?;
    separate_roots(&target, &gate::private_root(anchor)?)?;
    let (state, expected) = bound_anchor(vault, anchor, public, now)?;
    if state.erasure.as_ref().is_some_and(|f| f.held()) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let expected = expected.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let anchor_id = hex::<16>(&state.anchor_id).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    restore_inner(
        vault,
        root,
        public,
        RestoreAuthority {
            expected: &expected,
            anchor_id,
            transport: &anchor.join(ANCHOR_STATE),
        },
        now,
        test_mode,
    )
}
pub(crate) fn run_restore(vault: &Path, anchor: &Path, root: &Path, public_hex: &str) -> R<()> {
    let public = hex::<32>(public_hex).ok_or(StatusCode::BAD_REQUEST)?;
    restore_anchored(vault, anchor, root, public, crate::now_ms(), false)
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
    let anchor = base.join("independent-anchor");
    run_init(&server).unwrap();
    run_keygen(&keys).unwrap();
    run_vault_init(&vault, &keys).unwrap();
    let public_bytes = gate::capped_read(&keys.join("ledger.pub"), 128).unwrap();
    fresh_file(&server.join("ledger.pub"), &public_bytes).unwrap();
    let key = read_key(&keys).unwrap();
    let public = vault_public(&vault).unwrap();
    let now = crate::now_ms();
    anchor_init_inner(&anchor, &vault, &keys, &key, now).unwrap();
    let anchor_id = hex::<16>(
        &bound_anchor(&vault, &anchor, public, now)
            .unwrap()
            .0
            .anchor_id,
    )
    .unwrap();
    let store = PilotStore::open_for_test_with_anchor(&server, anchor_id).unwrap();
    let today = now.div_euclid(DAY);
    let b1 = server.join("export-first");
    export_inner(&store, &b1, now).unwrap();
    let first = sign_anchored(&b1, &vault, &anchor, &key, now + 1, true).unwrap();
    let anchor_one = gate::capped_read(&anchor.join(ANCHOR_STATE), MAX_ANCHOR).unwrap();
    assert_eq!(first.receipt.serial, 1);
    let first_bytes = gate::capped_read(&receipt_path(&vault, 1), MAX_MANIFEST).unwrap();
    assert!(
        import_inner(&store, &receipt_path(&vault, 1), now + 2).is_err(),
        "immutable receipt without anchor never admits"
    );
    import_inner(&store, &vault.join("latest.anchored.json"), now + 2).unwrap();

    // Existing user data never enters this synthetic proof. Five fresh
    // internally generated raids, then simulated UTC retention expiration.
    let mut st = local_open(&store.stage()).unwrap();
    let mut rg = local_open(&store.registry()).unwrap();
    for i in 1..=5u8 {
        activity(&mut rg, cred(i), today, true, true).unwrap();
        submit(
            &mut st,
            cred(i),
            packet(i, 1, today - GRACE + 2, "customs", Some(2)),
            today,
            &[],
        )
        .unwrap();
    }
    let event_day = today - GRACE + 2;
    let week_end = event_day + 6 - (event_day + 3) % 7;
    let later = (week_end + GRACE + 1) * DAY + now.rem_euclid(DAY);
    finalize(&mut st, later.div_euclid(DAY)).unwrap();
    // At week end + grace + 3, even with maintenance-day still in date, a stale
    // unmirrored exact candidate cannot be exported to refresh its lifetime.
    st.execute(
        "UPDATE continuity SET maintenance_day=?1",
        [(later + 2 * DAY).div_euclid(DAY)],
    )
    .unwrap();
    let midnight_export = server.join("export-expired-candidate");
    assert!(export_inner(&store, &midnight_export, later + 2 * DAY).is_err());
    assert!(!midnight_export.exists());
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
    // Hash-valid WAL header is still not an acceptable clean raw snapshot;
    // reject before SQLite can create any plaintext auxiliary file.
    let bad_header = server.join("synthetic-wal-header.db");
    let mut bad_bytes = std::fs::read(b2.join("stage.db")).unwrap();
    bad_bytes[18] = 2;
    bad_bytes[19] = 2;
    fresh_file(&bad_header, &bad_bytes).unwrap();
    let hash = digest_file(&bad_header).unwrap();
    assert!(verify_database(&bad_header, hash, bad_bytes.len() as u64, gate::STAGE_ID).is_err());
    assert!(inspect_archive(&bad_header).is_err());
    raw_sidecars(&bad_header, true).unwrap();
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
    // A prospect with authentic predecessor but a regressed or different-store
    // snapshot must be refused before writing immutable authority artifacts.
    let prior = verify_vault_history(&vault, public, later + 1)
        .unwrap()
        .unwrap();
    let mut regressed = m2.clone();
    regressed.store_id = "aa".repeat(16);
    assert!(prospective(&regressed, Some(&prior), later + 1).is_err());
    regressed = m2.clone();
    regressed.started_ms = prior.receipt.snapshot_started_ms - 1;
    assert!(prospective(&regressed, Some(&prior), later + 1).is_err());
    regressed = m2.clone();
    regressed.stage_seq = -1;
    assert!(prospective(&regressed, Some(&prior), later + 1).is_err());
    assert!(!receipt_path(&vault, 2).exists());
    // Simulate authorized manifest-first transport. The incoming staging
    // directory has a durable expiry record before receiving any raw bytes.
    let incoming = fresh_raw_dir(&vault.join("incoming").join("2"), &marker_for(&m2)).unwrap();
    write_manifest(&incoming, &m2).unwrap();
    for file in [
        "stage.db".to_owned(),
        "activity.db".to_owned(),
        archive_name(m2.new_chunk.as_ref().unwrap()),
    ] {
        let source = b2.join(&file);
        copy_verified(
            &source,
            &incoming.join(&file),
            digest_file(&source).unwrap(),
        )
        .unwrap();
    }
    // Crash window: immutable receipt exists but independent anchor update
    // was interrupted. Only the exact paired same-serial input can repair.
    let second = sign_inner(&incoming, &vault, &key, later + 1, true).unwrap();
    assert_eq!(
        bound_anchor(&vault, &anchor, public, later + 1)
            .unwrap()
            .1
            .unwrap()
            .receipt
            .serial,
        1
    );
    let transport_before = gate::verify_envelope_mode(
        &gate::capped_read(&vault.join("latest.receipt.json"), MAX_MANIFEST).unwrap(),
        public,
        later + 1,
        false,
    )
    .unwrap();
    assert_eq!(
        transport_before.receipt.serial, 1,
        "transport pointer cannot lead external anchor"
    );
    assert!(sign_anchored(&b1, &vault, &anchor, &key, later + 1, true).is_err());
    let mut wrong_bundle = m2.clone();
    wrong_bundle.stage_sha256 = "ab".repeat(32);
    let (_, head) = bound_anchor(&vault, &anchor, public, later + 1).unwrap();
    let prior = verify_vault_history(&vault, public, later + 1).unwrap();
    assert!(anchor_progress(head.as_ref(), prior.as_ref(), &wrong_bundle).is_err());
    assert!(
        import_inner(&store, &receipt_path(&vault, 2), later + 2).is_err(),
        "unanchored immutable receipt must not purge"
    );
    let repaired = sign_anchored(&incoming, &vault, &anchor, &key, later + 2, true).unwrap();
    assert_eq!(second.digest, repaired.digest);
    let anchor_two = gate::capped_read(&anchor.join(ANCHOR_STATE), MAX_ANCHOR).unwrap();
    assert_ne!(anchor_one, anchor_two);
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
    import_inner(&store, &vault.join("latest.anchored.json"), later + 2).unwrap();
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
    // Copy an authentic earlier receipt under a higher filename while
    // retaining a stale pointer: history must cover filename N, not payload N-1.
    let second_bytes = gate::capped_read(&receipt_path(&vault, 2), MAX_MANIFEST).unwrap();
    fresh_file(&receipt_path(&vault, 3), &second_bytes).unwrap();
    assert!(verify_vault_history(&vault, public, later + 2).is_err());
    std::fs::remove_file(receipt_path(&vault, 3)).unwrap();
    // Latest raw backup corruption cannot permit an otherwise valid receipt reissue.
    let activity = snapshot_path(&vault, 2).join("activity.db");
    let original = std::fs::read(&activity).unwrap();
    std::fs::remove_file(&activity).unwrap();
    assert!(sign_inner(&b2, &vault, &key, later + 2, true).is_err());
    fresh_file(&activity, b"synthetic corrupt").unwrap();
    assert!(sign_inner(&b2, &vault, &key, later + 2, true).is_err());
    std::fs::remove_file(&activity).unwrap();
    fresh_file(&activity, &original).unwrap();
    let mut abandoned = marker_for(&m2);
    abandoned.started_ms = later - FRESH - 1;
    abandoned.expires_ms = later - 1;
    let abandoned_restore = base.join(format!("restore-pending-{}", "ab".repeat(16)));
    private_new_dir(&abandoned_restore).unwrap();
    record_marker(&abandoned_restore, &abandoned).unwrap();
    fresh_file(
        &abandoned_restore.join("activity.db"),
        b"synthetic aborted restore",
    )
    .unwrap();
    fresh_file(&abandoned_restore.join("writer.lock"), b"").unwrap();
    gc_restore_parent(&base, later + 2).unwrap();
    assert!(!abandoned_restore.exists());
    // Remove the valid newest immutable receipt and stale the mutable
    // pointer: the vault *alone* now verifies as a complete old history.
    // The independently signed anchor still says serial 2 and refuses.
    std::fs::remove_file(receipt_path(&vault, 2)).unwrap();
    atomic_replace(&vault.join("latest.receipt.json"), &first_bytes).unwrap();
    assert_eq!(
        verify_vault_history(&vault, public, later + 2)
            .unwrap()
            .unwrap()
            .receipt
            .serial,
        1
    );
    let stale_target = base.join("refused-full-vault-rollback");
    assert!(restore_anchored(&vault, &anchor, &stale_target, public, later + 2, true).is_err());
    assert!(!stale_target.exists());
    assert!(sign_anchored(&b2, &vault, &anchor, &key, later + 2, true).is_err());
    fresh_file(&receipt_path(&vault, 2), &second_bytes).unwrap();
    // Missing anchor is refusal, not genesis or automatic adoption.
    std::fs::remove_file(anchor.join(ANCHOR_STATE)).unwrap();
    assert!(restore_anchored(&vault, &anchor, &stale_target, public, later + 2, true).is_err());
    assert!(sign_anchored(&b2, &vault, &anchor, &key, later + 2, true).is_err());
    fresh_file(&anchor.join(ANCHOR_STATE), &anchor_two).unwrap();
    let restored = base.join("restored");
    restore_anchored(&vault, &anchor, &restored, public, later + 2, true).unwrap();
    let restored_store = PilotStore::open_for_test_with_anchor(&restored, anchor_id).unwrap();
    let st = local_open(&restored_store.stage()).unwrap();
    let rg = local_open(&restored_store.registry()).unwrap();
    assert_eq!(
        pilot_registry_state(&rg).unwrap().1,
        (later + 2).div_euclid(DAY)
    );
    assert_eq!(
        receipt_guard_state(&st).unwrap().1,
        (later + 2).div_euclid(DAY)
    );
    drop(rg);
    require_authoritative_archive(&st, &proof).unwrap();
    assert_eq!(totals(&st).0, 0);
    let rows: i64 = st
        .query_row("SELECT count(*) FROM closed_periods", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
    drop(st);
    // Retrying exact bundle repairs latest and does not sign a new serial.
    assert_eq!(
        sign_anchored(&b2, &vault, &anchor, &key, later + 3, true)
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
    // Incomplete unsent export and partially received/snapshotted next serial
    // are expired by their durable marker even without a manifest/receipt.
    let mut partial = marker_for(&m2);
    partial.serial = 3;
    partial.new_chunk = None;
    let partial_snap = fresh_raw_dir(&snapshot_path(&vault, 3), &partial).unwrap();
    let partial_in = fresh_raw_dir(&vault.join("incoming").join("3"), &partial).unwrap();
    let partial_export = fresh_raw_dir(&server.join("export-partial"), &partial).unwrap();
    for d in [&partial_snap, &partial_in, &partial_export] {
        fresh_file(&d.join("stage.db"), b"synthetic incomplete raw bytes").unwrap();
        fresh_file(&d.join("stage.db-journal"), b"synthetic interrupted SQLite").unwrap();
    }
    let archive_file = vault
        .join("archives")
        .join(archive_name(second.receipt.archive_chain.last().unwrap()));
    let archive_bytes = std::fs::read(&archive_file).unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&archive_file)
        .unwrap()
        .write_all(b"synthetic corruption")
        .unwrap();
    assert!(
        gc_vault_inner(&vault, public, after).is_err(),
        "corrupt durable archive still fails serving/restore closed"
    );
    assert!(
        !partial_snap.exists()
            && !partial_in.exists()
            && !incoming.exists()
            && !snapshot_path(&vault, 2).exists(),
        "expiry independent of broken authority"
    );
    gc_exports(store.root(), after).unwrap();
    assert!(!partial_export.exists());
    let invalid = server.join("export-marker-corrupt");
    private_new_dir(&invalid).unwrap();
    fresh_file(&invalid.join(MARKER), b"broken marker").unwrap();
    fresh_file(&invalid.join("activity.db"), b"synthetic untrusted raw").unwrap();
    assert!(gc_exports(store.root(), after).is_err());
    assert!(!invalid.join("activity.db").exists() && invalid.join(MARKER).exists());
    assert!(
        archive_file.is_file(),
        "temporary expiry never removes permanent aggregate"
    );
    std::fs::remove_file(&archive_file).unwrap();
    fresh_file(&archive_file, &archive_bytes).unwrap();
    gc_vault_inner(&vault, public, after).unwrap();
    assert!(!snapshot_path(&vault, 2).exists());
    let refused = base.join("refused-old-restore");
    assert!(restore_anchored(&vault, &anchor, &refused, public, after, true).is_err());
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

#[test]
fn verified_temporary_erasure_independent_hold_crash_resume_and_restore() {
    // All paths and credentials below are generated in a new private fixture.
    let mut nonce = [0u8; 16];
    SystemRandom::new().fill(&mut nonce).unwrap();
    let base = std::env::temp_dir().join(format!("v3-erasure-proof-{}", hex_string(&nonce)));
    private_new_dir(&base).unwrap();
    let server = base.join("server");
    let keys = base.join("keys");
    let vault = base.join("vault");
    let anchor = base.join("anchor");
    run_init(&server).unwrap();
    run_keygen(&keys).unwrap();
    run_vault_init(&vault, &keys).unwrap();
    let public_bytes = gate::capped_read(&keys.join("ledger.pub"), 128).unwrap();
    fresh_file(&server.join("ledger.pub"), &public_bytes).unwrap();
    let key = read_key(&keys).unwrap();
    let public = vault_public(&vault).unwrap();
    let now = crate::now_ms();
    let today = now.div_euclid(DAY);
    anchor_init_inner(&anchor, &vault, &keys, &key, now).unwrap();
    let anchor_id = hex::<16>(
        &bound_anchor(&vault, &anchor, public, now)
            .unwrap()
            .0
            .anchor_id,
    )
    .unwrap();
    let store = PilotStore::open_for_test_with_anchor(&server, anchor_id).unwrap();
    let b1 = server.join("export-first");
    export_inner(&store, &b1, now).unwrap();
    sign_anchored(&b1, &vault, &anchor, &key, now + 1, true).unwrap();
    import_inner(&store, &vault.join("latest.anchored.json"), now + 2).unwrap();
    // Seal and independently mirror an older cohort. The erased installation
    // also contributed to that final unlinked archive: bytes must not change.
    let mut st = local_open(&store.stage()).unwrap();
    let mut rg = local_open(&store.registry()).unwrap();
    let older = today - GRACE;
    for i in 1..=6u8 {
        activity(&mut rg, cred(i), today, true, true).unwrap();
        submit(
            &mut st,
            cred(i),
            packet(i, 1, older, "customs", Some(2)),
            today,
            &[],
        )
        .unwrap();
    }
    let day0 = week_period(older).last + GRACE + 1;
    let later = day0 * DAY + now.rem_euclid(DAY);
    finalize(&mut st, day0).unwrap();
    let (old_archive, proof) =
        prepare_archive_file(&mut st, day0, 5, &archive_dir(&store).unwrap()).unwrap();
    let permanent_digest = digest_file(&old_archive).unwrap();
    drop(st);
    drop(rg);
    let b2 = server.join("export-sealed");
    export_inner(&store, &b2, later).unwrap();
    let second = sign_anchored(&b2, &vault, &anchor, &key, later + 1, true).unwrap();
    import_inner(&store, &vault.join("latest.anchored.json"), later + 2).unwrap();
    let permanent_owner = vault
        .join("archives")
        .join(archive_name(second.receipt.archive_chain.last().unwrap()));
    assert_eq!(digest_file(&permanent_owner).unwrap(), permanent_digest);
    // New linked facts from the same and five other synthetic installations.
    let mut st = local_open(&store.stage()).unwrap();
    let mut rg = local_open(&store.registry()).unwrap();
    for i in 1..=6u8 {
        submit(
            &mut st,
            cred(i),
            packet(10 + i, 1, day0, "customs", Some(1)),
            day0,
            &[],
        )
        .unwrap();
    }
    for i in 1..=6u8 {
        submit(
            &mut st,
            cred(i),
            packet(20 + i, 1, day0 + 1, "customs", Some(1)),
            day0 + 1,
            &[],
        )
        .unwrap();
    }
    let current = day0 + GRACE + 1;
    let at = current * DAY + now.rem_euclid(DAY);
    finalize(&mut st, current).unwrap();
    submit(
        &mut st,
        cred(1),
        packet(21, 2, day0 + 1, "customs", Some(4)),
        current,
        &[],
    )
    .unwrap();
    submit(
        &mut st,
        cred(2),
        packet(99, 1, current, "woods", Some(1)),
        current,
        &[],
    )
    .unwrap();
    activity(&mut rg, cred(1), current, false, true).unwrap();
    activity(&mut rg, cred(2), current, false, true).unwrap();
    let other_before = rights::linked_counts(&st, &cred(2).id).unwrap();
    let target_before = rights::linked_counts(&st, &cred(1).id).unwrap();
    assert_eq!(
        (
            target_before.staged,
            target_before.weekly,
            target_before.receipt_days
        ),
        (1, 1, 1)
    );
    let activity_before:(i64,i64,i64)=rg.query_row("SELECT sum(new_registrations),sum(active_installations),sum(uploading_installations) FROM activity_daily",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(totals(&st).0, 13);
    assert_eq!(receipt_counts(&st, current), (2, 1, 1));
    drop(st);
    drop(rg);
    let b3 = server.join("export-pre-erase");
    export_inner(&store, &b3, at).unwrap();
    let third = sign_anchored(&b3, &vault, &anchor, &key, at + 1, true).unwrap();
    import_inner(&store, &vault.join("latest.anchored.json"), at + 2).unwrap();
    let old_anchor = gate::capped_read(&anchor.join(ANCHOR_STATE), MAX_ANCHOR).unwrap();
    let mut st = local_open(&store.stage()).unwrap();
    let mut rg = local_open(&store.registry()).unwrap();
    let case = rights::verified_synthetic_case(&mut rg, "erase", cred(1), at + 3).unwrap();
    let req = erase::EraseRequest {
        operation: case,
        store_id: hex_string(&third.store),
        base_serial: third.receipt.serial,
        base_digest: hex_string(&third.digest),
    };
    erase::start_pair(&mut st, &mut rg, &req, at + 5).unwrap();
    assert!(store.admit(&mut rg, &mut st, at + 5).is_err());
    assert_eq!(totals(&st).0, 13);
    drop(st);
    drop(rg);
    assert!(export_inner(&store, &server.join("export-refused-held"), at + 5).is_err());
    assert!(erase::apply_verified(&store, &old_anchor, at + 5).is_err()); // no deletion without signed hold
    // Simulate interruption immediately after the independent signed hold,
    // before old snapshots have been removed. Restore MUST still refuse.
    let (mut state, _) = bound_anchor(&vault, &anchor, public, at + 5).unwrap();
    state.erasure = Some(erase::EraseFence {
        request: req.clone(),
        disposition: erase::EraseDisposition::Erased,
        completed_digest: None,
    });
    let held_bytes = sign_anchor(&state, &key).unwrap();
    atomic_replace(&anchor.join(ANCHOR_STATE), &held_bytes).unwrap();
    assert!(snapshot_path(&vault, 3).exists());
    let refused = base.join("refused-old-restore");
    assert!(restore_anchored(&vault, &anchor, &refused, public, at + 5, true).is_err());
    assert!(!refused.exists());
    let permit = base.join("hold-permit.json");
    hold_inner(&req, &vault, &anchor, &permit, &key, at + 6, true).unwrap();
    assert!(!snapshot_path(&vault, 3).exists());
    assert!(receipt_path(&vault, 3).exists());
    assert!(permanent_owner.is_file());
    let permit_bytes = gate::capped_read(&permit, MAX_ANCHOR).unwrap();
    // Simulate a crash after stage commit but before the registry transaction.
    let mut st = local_open(&store.stage()).unwrap();
    let mut rg = local_open(&store.registry()).unwrap();
    let p = erase::state(&st).unwrap().unwrap();
    erase::redact_stage(
        &mut st,
        &p,
        &cred(1).id,
        at + 6,
        erase::EraseDisposition::Erased,
    )
    .unwrap();
    assert_eq!(
        rights::linked_counts(&st, &cred(1).id).unwrap(),
        rights::LinkedCounts::default()
    );
    assert!(verify_registry(&rg, cred(1)).is_ok());
    assert!(store.admit(&mut rg, &mut st, at + 6).is_err());
    drop(st);
    drop(rg);
    erase::apply_verified(&store, &permit_bytes, at + 7).unwrap();
    erase::apply_verified(&store, &permit_bytes, at + 8).unwrap();
    let st = local_open(&store.stage()).unwrap();
    let mut rg = local_open(&store.registry()).unwrap();
    assert_eq!(
        rights::linked_counts(&st, &cred(1).id).unwrap(),
        rights::LinkedCounts::default()
    );
    assert_eq!(
        rights::linked_counts(&st, &cred(2).id).unwrap(),
        other_before
    );
    assert_eq!(totals(&st).0, 11);
    assert_eq!(receipt_counts(&st, current), (2, 1, 1));
    let spent: i64 = st
        .query_row(
            "SELECT erased_accepted FROM receipt_totals WHERE day=?1",
            [current],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(spent, 1);
    let old_after:(i64,i64,i64)=rg.query_row("SELECT sum(new_registrations),sum(active_installations),sum(uploading_installations) FROM activity_daily",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(old_after, activity_before);
    assert_eq!(verify_registry(&rg, cred(1)), Err(StatusCode::UNAUTHORIZED));
    assert_eq!(
        activity(&mut rg, cred(1), current, true, false),
        Err(StatusCode::UNAUTHORIZED)
    );
    assert!(erase::credential_retired(&rg, &cred(1).id, current + GRACE).unwrap());
    assert!(!erase::credential_retired(&rg, &cred(1).id, current + GRACE + 1).unwrap());
    assert_eq!(digest_file(&permanent_owner).unwrap(), permanent_digest);
    drop(st);
    drop(rg);
    assert!(!b3.exists());
    let b4 = server.join("export-redacted");
    let m4 = export_inner(&store, &b4, at + 9).unwrap();
    assert_eq!(m4.erasure.as_ref(), Some(&req));
    assert!(m4.new_chunk.is_none());
    let raw = std::fs::read(b4.join("stage.db")).unwrap();
    assert!(!raw.windows(32).any(|w| w == [21u8; 32]));
    let raw_registry = std::fs::read(b4.join("activity.db")).unwrap();
    assert!(!raw_registry.windows(16).any(|w| w == cred(1).id));
    let incoming = fresh_raw_dir(
        &vault.join("incoming").join(m4.serial.to_string()),
        &marker_for(&m4),
    )
    .unwrap();
    for (name, digest) in [
        ("stage.db", &m4.stage_sha256),
        ("activity.db", &m4.activity_sha256),
    ] {
        copy_verified(
            &b4.join(name),
            &incoming.join(name),
            hex::<32>(digest).unwrap(),
        )
        .unwrap();
    }
    write_manifest(&incoming, &m4).unwrap();
    // Simulate loss after durable new immutable receipt but before the
    // independent anchor update. Restore remains held, not auto-adopted.
    let fourth = sign_inner_impl(&incoming, &vault, &key, at + 10, true, Some(&req)).unwrap();
    let denied = base.join("refused-before-anchor-complete");
    assert!(restore_anchored(&vault, &anchor, &denied, public, at + 10, true).is_err());
    assert!(!denied.exists());
    let completed = sign_anchored(&incoming, &vault, &anchor, &key, at + 11, true).unwrap();
    assert_eq!(completed.digest, fourth.digest);
    let (state, _) = bound_anchor(&vault, &anchor, public, at + 11).unwrap();
    assert!(state.erasure.as_ref().is_some_and(|f| !f.held()));
    // Another exact replay is safe after the anchor commit.
    assert_eq!(
        sign_anchored(&incoming, &vault, &anchor, &key, at + 11, true)
            .unwrap()
            .digest,
        fourth.digest
    );
    import_inner(&store, &vault.join("latest.anchored.json"), at + 12).unwrap();
    let st = local_open(&store.stage()).unwrap();
    let rg = local_open(&store.registry()).unwrap();
    erase::require_idle(&st, &rg).unwrap();
    drop(st);
    drop(rg);
    // The verified independent restore uses only the scrubbed new pair. Both
    // original immutable aggregate chunks and audit receipts survive.
    let restored = base.join("restored-clean");
    restore_anchored(&vault, &anchor, &restored, public, at + 13, true).unwrap();
    let rstore = PilotStore::open_for_test_with_anchor(&restored, anchor_id).unwrap();
    let st = local_open(&rstore.stage()).unwrap();
    let rg = local_open(&rstore.registry()).unwrap();
    erase::require_idle(&st, &rg).unwrap();
    assert_eq!(
        rights::linked_counts(&st, &cred(1).id).unwrap(),
        rights::LinkedCounts::default()
    );
    assert_eq!(verify_registry(&rg, cred(1)), Err(StatusCode::UNAUTHORIZED));
    assert_eq!(totals(&st).0, 11);
    assert_eq!(digest_file(&permanent_owner).unwrap(), permanent_digest);
    assert_eq!(digest_file(&old_archive).unwrap(), permanent_digest);
    assert!(
        receipt_path(&vault, 1).is_file()
            && receipt_path(&vault, 3).is_file()
            && !snapshot_path(&vault, 3).exists()
    );
    assert_eq!(proof.digest, permanent_digest);
    drop(st);
    drop(rg);
    drop(rstore);
    drop(store);
    // Remove only this fresh synthetic directory (no symlinks).
    fn clean(base: &Path, p: &Path) {
        let r = std::fs::canonicalize(p).unwrap();
        assert!(r.starts_with(base));
        for e in std::fs::read_dir(&r).unwrap() {
            let e = e.unwrap();
            let t = e.file_type().unwrap();
            assert!(!t.is_symlink());
            if t.is_dir() {
                clean(base, &e.path());
            } else {
                assert!(t.is_file());
                std::fs::remove_file(e.path()).unwrap();
            }
        }
        std::fs::remove_dir(r).unwrap();
    }
    let safe = std::fs::canonicalize(&base).unwrap();
    clean(&safe, &safe);
}

#[test]
fn signed_indeterminate_case_expiry_reopens_only_fresh_pair_not_old_restore() {
    signed_indeterminate_fixture(false);
}
#[test]
fn independently_signed_terminal_after_prior_success_converges_without_more_erasure() {
    signed_indeterminate_fixture(true);
}
#[cfg(test)]
fn signed_indeterminate_fixture(completed_first: bool) {
    // All paths/keys/contributions are freshly generated synthetic fixtures.
    let mut nonce = [0u8; 16];
    SystemRandom::new().fill(&mut nonce).unwrap();
    let base =
        std::env::temp_dir().join(format!("v3-erasure-indeterminate-{}", hex_string(&nonce)));
    private_new_dir(&base).unwrap();
    let server = base.join("server");
    let keys = base.join("keys");
    let vault = base.join("vault");
    let anchor = base.join("anchor");
    run_init(&server).unwrap();
    run_keygen(&keys).unwrap();
    run_vault_init(&vault, &keys).unwrap();
    let public_bytes = gate::capped_read(&keys.join("ledger.pub"), 128).unwrap();
    fresh_file(&server.join("ledger.pub"), &public_bytes).unwrap();
    let key = read_key(&keys).unwrap();
    let public = vault_public(&vault).unwrap();
    let now = crate::now_ms();
    let today = now.div_euclid(DAY);
    anchor_init_inner(&anchor, &vault, &keys, &key, now).unwrap();
    let anchor_id = hex::<16>(
        &bound_anchor(&vault, &anchor, public, now)
            .unwrap()
            .0
            .anchor_id,
    )
    .unwrap();
    let store = PilotStore::open_for_test_with_anchor(&server, anchor_id).unwrap();
    let mut stage = local_open(&store.stage()).unwrap();
    let mut registry = local_open(&store.registry()).unwrap();
    activity(&mut registry, cred(1), today, true, true).unwrap();
    submit(
        &mut stage,
        cred(1),
        packet(1, 1, today, "customs", Some(1)),
        today,
        &[],
    )
    .unwrap();
    drop(stage);
    drop(registry);
    let b1 = server.join("export-before");
    export_inner(&store, &b1, now).unwrap();
    let first = sign_anchored(&b1, &vault, &anchor, &key, now + 1, true).unwrap();
    import_inner(&store, &vault.join("latest.anchored.json"), now + 2).unwrap();
    let mut stage = local_open(&store.stage()).unwrap();
    let mut registry = local_open(&store.registry()).unwrap();
    // A later contribution MUST survive (otherwise old raw snapshot restored).
    activity(&mut registry, cred(2), today, true, true).unwrap();
    submit(
        &mut stage,
        cred(2),
        packet(2, 1, today, "woods", Some(2)),
        today,
        &[],
    )
    .unwrap();
    let case = rights::verified_synthetic_case(&mut registry, "erase", cred(1), now + 3).unwrap();
    let req = erase::EraseRequest {
        operation: case,
        store_id: hex_string(&first.store),
        base_serial: first.receipt.serial,
        base_digest: hex_string(&first.digest),
    };
    erase::start_pair(&mut stage, &mut registry, &req, now + 5).unwrap();
    drop(stage);
    drop(registry);
    let held = base.join("hold.json");
    hold_inner(&req, &vault, &anchor, &held, &key, now + 6, true).unwrap();
    let held_bytes = gate::capped_read(&held, MAX_ANCHOR).unwrap();
    let (later, expected) = if completed_first {
        // Source processed the original permit, but its result was lost before
        // the owner's independent authority chose a conservative disposition.
        let (_, result) = erase::apply_verified(&store, &held_bytes, now + 7).unwrap();
        assert_eq!(result, erase::EraseDisposition::Erased);
        let old_terminal = server.join("export-prior-terminal");
        let old = export_inner(&store, &old_terminal, now + 8).unwrap();
        assert_eq!(
            old.erasure_disposition,
            Some(erase::EraseDisposition::Erased)
        );
        (now + 9, 1)
    } else {
        // Case proof is still valid, so an indeterminate permit cannot dodge a feasible erasure.
        let wrong_permit = base.join("wrong-case-expired.json");
        indeterminate_hold_inner(
            &vault,
            &anchor,
            &wrong_permit,
            &key,
            (&req.operation, erase::EraseDisposition::CaseExpired),
            now + 7,
            true,
        )
        .unwrap();
        let wrong_bytes = gate::capped_read(&wrong_permit, MAX_ANCHOR).unwrap();
        assert!(erase::apply_verified(&store, &wrong_bytes, now + 8).is_err());
        let later = now + 8 * DAY;
        let mut stage = local_open(&store.stage()).unwrap();
        let registry = local_open(&store.registry()).unwrap();
        finalize(&mut stage, later.div_euclid(DAY)).unwrap();
        expire_inactive(&registry, later.div_euclid(DAY)).unwrap();
        assert_eq!(totals(&stage).0, 2);
        drop(stage);
        drop(registry);
        assert!(erase::apply_verified(&store, &held_bytes, later).is_err());
        (later, 2)
    };
    let refused = base.join("old-refused");
    assert!(restore_anchored(&vault, &anchor, &refused, public, later, true).is_err());
    assert!(!refused.exists());
    let failed_permit = base.join("terminal-indeterminate.json");
    indeterminate_hold_inner(
        &vault,
        &anchor,
        &failed_permit,
        &key,
        (&req.operation, erase::EraseDisposition::CaseExpired),
        later + 1,
        true,
    )
    .unwrap();
    let failed_bytes = gate::capped_read(&failed_permit, MAX_ANCHOR).unwrap();
    let (_, outcome) = erase::apply_verified(&store, &failed_bytes, later + 2).unwrap();
    assert_eq!(outcome, erase::EraseDisposition::CaseExpired);
    assert!(!outcome.successful());
    assert!(erase::apply_verified(&store, &held_bytes, later + 2).is_err());
    let stage = local_open(&store.stage()).unwrap();
    let registry = local_open(&store.registry()).unwrap();
    assert!(erase::require_idle(&stage, &registry).is_err());
    assert_eq!(totals(&stage).0, expected);
    assert_eq!(
        verify_registry(&registry, cred(1)).is_ok(),
        !completed_first
    );
    drop(stage);
    drop(registry);
    assert!(!b1.exists() && !snapshot_path(&vault, 1).exists() && receipt_path(&vault, 1).exists());
    assert!(!server.join("export-prior-terminal").exists());
    let b2 = server.join("export-failure-fresh");
    let m = export_inner(&store, &b2, later + 3).unwrap();
    assert_eq!(
        m.erasure_disposition,
        Some(erase::EraseDisposition::CaseExpired)
    );
    let (state, head) = bound_anchor(&vault, &anchor, public, later + 3).unwrap();
    let mut falsely_completed = m.clone();
    falsely_completed.erasure_disposition = Some(erase::EraseDisposition::Erased);
    assert!(authorize_erase_bundle(&state, head.as_ref(), &falsely_completed).is_err());
    let incoming = fresh_raw_dir(
        &vault.join("incoming").join(m.serial.to_string()),
        &marker_for(&m),
    )
    .unwrap();
    for (name, digest) in [
        ("stage.db", &m.stage_sha256),
        ("activity.db", &m.activity_sha256),
    ] {
        copy_verified(
            &b2.join(name),
            &incoming.join(name),
            hex::<32>(digest).unwrap(),
        )
        .unwrap();
    }
    write_manifest(&incoming, &m).unwrap();
    let second = sign_anchored(&incoming, &vault, &anchor, &key, later + 4, true).unwrap();
    assert_eq!(second.receipt.serial, 2);
    let (done, _) = bound_anchor(&vault, &anchor, public, later + 4).unwrap();
    let fence = done.erasure.unwrap();
    assert!(!fence.held() && !fence.disposition.successful());
    import_inner(&store, &vault.join("latest.anchored.json"), later + 5).unwrap();
    let stage = local_open(&store.stage()).unwrap();
    let registry = local_open(&store.registry()).unwrap();
    erase::require_idle(&stage, &registry).unwrap();
    assert_eq!(totals(&stage).0, expected);
    drop(stage);
    drop(registry);
    let restored = base.join("restored-fresh");
    restore_anchored(&vault, &anchor, &restored, public, later + 6, true).unwrap();
    let restored_store = PilotStore::open_for_test_with_anchor(&restored, anchor_id).unwrap();
    let stage = local_open(&restored_store.stage()).unwrap();
    let registry = local_open(&restored_store.registry()).unwrap();
    erase::require_idle(&stage, &registry).unwrap();
    assert_eq!(totals(&stage).0, expected);
    assert_eq!(
        verify_registry(&registry, cred(1)).is_ok(),
        !completed_first
    );
    assert!(verify_registry(&registry, cred(2)).is_ok());
    assert!(!snapshot_path(&vault, 1).exists() && receipt_path(&vault, 1).exists());
    drop(stage);
    drop(registry);
    drop(restored_store);
    drop(store);
    fn clean(base: &Path, p: &Path) {
        let r = std::fs::canonicalize(p).unwrap();
        assert!(r.starts_with(base));
        for e in std::fs::read_dir(&r).unwrap() {
            let e = e.unwrap();
            let t = e.file_type().unwrap();
            assert!(!t.is_symlink());
            if t.is_dir() {
                clean(base, &e.path());
            } else {
                assert!(t.is_file());
                std::fs::remove_file(e.path()).unwrap();
            }
        }
        std::fs::remove_dir(r).unwrap();
    }
    let safe = std::fs::canonicalize(&base).unwrap();
    clean(&safe, &safe);
}
