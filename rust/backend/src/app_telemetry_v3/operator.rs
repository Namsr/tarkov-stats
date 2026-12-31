//! Aggregate-only off-host authority. Operator commands never copy source
//! stage/activity databases, temporary raid facts, credentials, or raw backups.
//! Only exact inspected projected archive chunks and signed chain metadata cross
//! hosts. Recovery deliberately initializes fresh local databases.
use super::super::gate::{
    self, AnchorState, Chunk, Envelope, MAX_ANCHOR, PilotStore, Receipt, Verified,
};
use super::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::{collections::BTreeSet, io::Write};
const MAX_MANIFEST: usize = 1024 * 1024;
const RESTORE_MARKER: &str = "PENDING.json";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u32,
    store_id: String,
    serial: i64,
    previous_receipt_sha256: Option<String>,
    archive_cursor: i64,
    archive_chain: Vec<Chunk>,
    new_chunk: Option<Chunk>,
}
struct Loaded {
    manifest: Bundle,
    bytes: Vec<u8>,
    digest: [u8; 32],
}
fn valid_chunk(c: &Chunk) -> bool {
    c.first >= 0
        && c.through >= c.first
        && c.through <= 1000000
        && c.through
            .checked_add(4)
            .is_some_and(|x| x.rem_euclid(7) == 0)
        && hex::<32>(&c.sha256).is_some()
        && hex::<32>(&c.logical_sha256).is_some()
}
fn same_chunk(a: &Chunk, b: &Chunk) -> bool {
    a.first == b.first
        && a.through == b.through
        && a.sha256 == b.sha256
        && a.logical_sha256 == b.logical_sha256
}
fn same_chain(a: &[Chunk], b: &[Chunk]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_chunk(x, y))
}
fn archive_name(c: &Chunk) -> String {
    format!("sealed-{}-{}.db", c.first, c.through)
}
fn validate_manifest(m: &Bundle) -> R<()> {
    if m.version != 2
        || hex::<16>(&m.store_id).is_none()
        || !(1..100000).contains(&m.serial)
        || (m.serial == 1) != m.previous_receipt_sha256.is_none()
        || m.previous_receipt_sha256
            .as_deref()
            .is_some_and(|h| hex::<32>(h).is_none())
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut cursor = -1i64;
    for c in &m.archive_chain {
        if !valid_chunk(c) || cursor.checked_add(1) != Some(c.first) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        cursor = c.through;
    }
    if cursor != m.archive_cursor
        || if m.serial == 1 {
            m.new_chunk.is_some() || !m.archive_chain.is_empty()
        } else {
            m.archive_chain.len() != m.serial as usize - 1
                || !m.new_chunk.as_ref().is_some_and(|c| {
                    m.archive_chain
                        .last()
                        .is_some_and(|last| same_chunk(c, last))
                })
        }
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn load_manifest(bytes: Vec<u8>) -> R<Loaded> {
    if bytes.is_empty() || bytes.len() > MAX_MANIFEST {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let manifest: Bundle = serde_json::from_slice(&bytes).map_err(unavailable)?;
    validate_manifest(&manifest)?;
    let digest = Sha256::digest(&bytes).into();
    Ok(Loaded {
        manifest,
        bytes,
        digest,
    })
}
fn serialize_manifest(m: Bundle) -> R<Loaded> {
    load_manifest(serde_json::to_vec(&m).map_err(unavailable)?)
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
// The owner machine is Windows. Private authority and aggregate files must be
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
    // Owner-side Windows aggregate/authority copies stay encrypted,
    // even if an explicit path lost its EFS inheritance policy.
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
    for d in ["archives", "receipts", "manifests", "incoming"] {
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
    if head.is_some() {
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
    recover_owner_publications(vault, None)?;
    let public: [u8; 32] = key.public_key().as_ref().try_into().map_err(unavailable)?;
    if verify_vault_history(vault, public, now, None)?.is_some()
        || vault.join(ANCHOR_BINDING).exists()
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut id = [0u8; 16];
    SystemRandom::new().fill(&mut id).map_err(unavailable)?;
    let state = AnchorState {
        version: 2,
        public_key: hex_string(&public),
        anchor_id: hex_string(&id),
        receipt: None,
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
fn names(dir: &Path) -> R<BTreeSet<String>> {
    gate::private_root(dir)?;
    std::fs::read_dir(dir)
        .map_err(unavailable)?
        .map(|e| {
            e.map_err(unavailable)?
                .file_name()
                .into_string()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
        })
        .collect()
}
// Interrupted atomic publications may leave a private random staging name,
// including a second hard link to an immutable file already published. Remove
// only exact generated temp names under the corresponding exclusive lock.
fn remove_publication_temps(dir: &Path, owner: bool) -> R<()> {
    let mut temps = Vec::new();
    for name in names(dir)? {
        if let Some(nonce) = name.strip_prefix(".pending-") {
            if nonce.len() != 32
                || !nonce
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                || temps.len() >= 128
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let path = dir.join(name);
            gate::regular(&path)?;
            if owner {
                require_owner_encryption(&path)?;
            }
            let m = std::fs::symlink_metadata(&path).map_err(unavailable)?;
            if m.len() > gate::CAP {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 || m.nlink() > 2 {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
            }
            temps.push(path);
        }
    }
    if !temps.is_empty() {
        for path in temps {
            std::fs::remove_file(path).map_err(unavailable)?;
        }
        sync_dir(dir)?;
    }
    Ok(())
}
fn recover_owner_publications(vault: &Path, anchor: Option<&Path>) -> R<()> {
    remove_publication_temps(vault, true)?;
    for d in ["archives", "receipts", "manifests"] {
        remove_publication_temps(&vault.join(d), true)?;
    }
    let incoming = vault.join("incoming");
    for name in names(&incoming)? {
        parse_serial(&name)?;
        remove_publication_temps(&incoming.join(name), true)?;
    }
    if let Some(anchor) = anchor {
        remove_publication_temps(anchor, true)?;
    }
    Ok(())
}
fn strict_names(dir: &Path, expected: &BTreeSet<String>) -> R<()> {
    if names(dir)? != *expected {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn read_bundle(dir: &Path) -> R<Loaded> {
    let d = gate::private_root(dir)?;
    load_manifest(gate::capped_read(&d.join("manifest.json"), MAX_MANIFEST)?)
}
fn bundle_names(m: &Bundle) -> BTreeSet<String> {
    let mut out = BTreeSet::from(["manifest.json".to_owned()]);
    if let Some(c) = &m.new_chunk {
        out.insert(archive_name(c));
    }
    out
}
fn verify_archive(path: &Path, c: &Chunk, store: &str, owner: bool) -> R<u64> {
    if owner {
        require_owner_encryption(path)?;
    }
    let size = bounded_regular(path, None)?;
    let p = inspect_archive(path)?;
    if hex_string(&p.store) != store
        || (p.first, p.through) != (c.first, c.through)
        || hex_string(&p.digest) != c.sha256
        || hex_string(&p.logical) != c.logical_sha256
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(size)
}
fn verify_bundle_files(dir: &Path, b: &Loaded, owner: bool) -> R<()> {
    strict_names(dir, &bundle_names(&b.manifest))?;
    let actual = read_bundle(dir)?;
    if actual.digest != b.digest || actual.bytes != b.bytes {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if owner {
        require_owner_encryption(dir)?;
        require_owner_encryption(&dir.join("manifest.json"))?;
    }
    if let Some(c) = &b.manifest.new_chunk {
        verify_archive(&dir.join(archive_name(c)), c, &b.manifest.store_id, owner)?;
    }
    Ok(())
}
/// After exact signed ACK is already committed, an interrupted removal of a
/// projected duplicate may leave only its manifest. Verify the retained exact
/// manifest and every still-present expected file; refuse any unknown entry.
fn verify_acknowledged_bundle(dir: &Path, b: &Loaded) -> R<()> {
    let present = names(dir)?;
    if !present.contains("manifest.json")
        || !present.is_subset(&bundle_names(&b.manifest))
        || read_bundle(dir)?.digest != b.digest
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if let Some(c) = &b.manifest.new_chunk
        && present.contains(&archive_name(c))
    {
        verify_archive(&dir.join(archive_name(c)), c, &b.manifest.store_id, false)?;
    }
    Ok(())
}
fn export_dirs(root: &Path) -> R<Vec<PathBuf>> {
    let root = gate::private_root(root)?;
    let mut exports = Vec::new();
    for name in names(&root)? {
        if name.starts_with("export-") {
            let p = root.join(&name);
            let d = gate::private_root(&p)?;
            if d.parent() != Some(root.as_path()) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            exports.push(d);
        }
    }
    if exports.len() > 1 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(exports)
}
fn receipt_matches(r: &Receipt, b: &Loaded) -> bool {
    let m = &b.manifest;
    r.version == 2
        && r.store_id == m.store_id
        && r.serial == m.serial
        && r.previous_receipt_sha256 == m.previous_receipt_sha256
        && r.manifest_sha256 == hex_string(&b.digest)
        && r.archive_cursor == m.archive_cursor
        && same_chain(&r.archive_chain, &m.archive_chain)
}
fn prospective(b: &Loaded, prior: Option<&Verified>, now: i64) -> R<()> {
    let m = &b.manifest;
    validate_manifest(m)?;
    if prior.map_or(1, |p| p.receipt.serial + 1) != m.serial
        || prior.map(|p| hex_string(&p.digest)) != m.previous_receipt_sha256
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if let Some(p) = prior {
        let old = &p.receipt;
        if old.store_id != m.store_id
            || old.verified_ms > now
            || old.archive_cursor >= m.archive_cursor
            || m.archive_chain.len() != old.archive_chain.len() + 1
            || !old
                .archive_chain
                .iter()
                .zip(&m.archive_chain)
                .all(|(a, b)| same_chunk(a, b))
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ok(())
}
fn export_inner(store: &PilotStore, dest: &Path, now: i64) -> R<Loaded> {
    let _lease = store.acquire()?;
    let root = store.root();
    if !dest.is_absolute()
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
    let resolved_dest = root.join(dest.file_name().ok_or(StatusCode::SERVICE_UNAVAILABLE)?);
    let dest = resolved_dest.as_path();
    let mut st = local_open(&store.stage())?;
    let rg = local_open(&store.registry())?;
    erase::require_idle(&st, &rg)?;
    let prior = reconcile_receipt(store, &rg, &mut st, now)?;
    let (lineage, cursor, _, sealed) = store.identity(&rg, &st)?;
    if let Some(p) = &prior {
        finish_ack_tombstone(root, &p.receipt, p.digest)?;
    }
    let current = export_dirs(root)?;
    if let Some(existing) = current.first() {
        if existing != dest {
            return Err(StatusCode::CONFLICT);
        }
        remove_publication_temps(existing, false)?;
        if names(existing)?.contains("manifest.json") {
            let b = read_bundle(existing)?;
            if b.manifest.store_id != hex_string(&lineage) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            if prior
                .as_ref()
                .is_some_and(|p| receipt_matches(&p.receipt, &b))
            {
                verify_bundle_files(existing, &b, false)?;
                return Ok(b);
            }
            prospective(&b, prior.as_ref(), now)?;
            // Even a complete unacknowledged transport copy is not authority:
            // recheck current retention and the exact native prepared tuple
            // below on every retry, before any bytes can leave the VPS.
        }
    }
    let usage = store.precheck()?;
    require_retention_safe(&st)?;
    if has_overdue_candidates(&st, now.div_euclid(DAY))? {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut chain = prior
        .as_ref()
        .map(|p| p.receipt.archive_chain.clone())
        .unwrap_or_default();
    let (new, source, size) = if prior.is_none() {
        if cursor != -1 || pending_archive(&st)?.is_some() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        (None, None, 0)
    } else {
        let Some((id, first, through, k, logical, Some(digest))) = pending_archive(&st)? else {
            return Err(StatusCode::CONFLICT);
        };
        if id != lineage
            || cursor.checked_add(1) != Some(first)
            || through > sealed
            || through > now.div_euclid(DAY) - GRACE - 1
        {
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
        let c = Chunk {
            first,
            through,
            sha256: hex_string(&proof.digest),
            logical_sha256: hex_string(&logical),
        };
        let size = verify_archive(&source, &c, &hex_string(&lineage), false)?;
        chain.push(c.clone());
        (Some(c), Some(source), size)
    };
    let b = serialize_manifest(Bundle {
        version: 2,
        store_id: hex_string(&lineage),
        serial: prior.as_ref().map_or(1, |p| p.receipt.serial + 1),
        previous_receipt_sha256: prior.as_ref().map(|p| hex_string(&p.digest)),
        archive_cursor: chain.last().map_or(-1, |c| c.through),
        archive_chain: chain,
        new_chunk: new,
    })?;
    prospective(&b, prior.as_ref(), now)?;
    if size
        .checked_add(MAX_MANIFEST as u64)
        .and_then(|n| n.checked_add(32 * 1024 * 1024))
        .is_none_or(|n| n > usage.storage_available)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if current.is_empty() {
        private_new_dir(dest)?;
    }
    let present = names(dest)?;
    if !present.is_subset(&bundle_names(&b.manifest)) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if present.contains("manifest.json") && read_bundle(dest)?.bytes != b.bytes {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Manifest first binds a partially written export to the exact candidate.
    // An old empty/chunk-only directory is resumed only at this exact sole
    // requested destination against the verified native pending projection.
    if let Some(c) = &b.manifest.new_chunk
        && present.contains(&archive_name(c))
    {
        verify_archive(&dest.join(archive_name(c)), c, &b.manifest.store_id, false)?;
    }
    if !present.contains("manifest.json") {
        fresh_file(&dest.join("manifest.json"), &b.bytes)?;
    }
    if let (Some(c), Some(src)) = (&b.manifest.new_chunk, source) {
        copy_verified(
            &src,
            &dest.join(archive_name(c)),
            hex::<32>(&c.sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        )?;
    }
    verify_bundle_files(dest, &b, false)?;
    store.postcheck()?;
    Ok(b)
}
pub(crate) fn run_export(root: &Path, dest: &Path) -> R<()> {
    let b = export_inner(&PilotStore::open(root)?, dest, crate::now_ms())?;
    println!(
        "{}",
        json!({"serial":b.manifest.serial,"archive_cursor":b.manifest.archive_cursor,"manifest_sha256":hex_string(&b.digest)})
    );
    Ok(())
}
pub(super) fn gc_exports(root: &Path, _now: i64) -> R<()> {
    // Unlike old raw snapshots, a projected archive export has no age expiry.
    // Unknown/partial inventories (including legacy raw files) are never copied,
    // parsed as database data, or silently deleted by this operator.
    for d in export_dirs(root)? {
        remove_publication_temps(&d, false)?;
        let present = names(&d)?;
        if present.is_empty() {
            continue;
        }
        if !present.contains("manifest.json") {
            // Legacy chunk-only interruption: inspect only a canonical archive
            // filename; exact pending lineage is checked on explicit export.
            if present.len() != 1 {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let name = present
                .iter()
                .next()
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            let Some((a, b)) = name
                .strip_prefix("sealed-")
                .and_then(|n| n.strip_suffix(".db"))
                .and_then(|n| n.split_once('-'))
            else {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            };
            let first = a.parse::<i64>().map_err(unavailable)?;
            let through = b.parse::<i64>().map_err(unavailable)?;
            if first < 0
                || through < first
                || through > 1000000
                || *name != format!("sealed-{first}-{through}.db")
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let proof = inspect_archive(&d.join(name))?;
            if (proof.first, proof.through) != (first, through) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            continue;
        }
        let b = read_bundle(&d)?;
        verify_acknowledged_bundle(&d, &b)?;
    }
    Ok(())
}
fn receipt_path(vault: &Path, serial: i64) -> PathBuf {
    vault.join("receipts").join(format!("{serial}.json"))
}
fn manifest_path(vault: &Path, serial: i64) -> PathBuf {
    vault.join("manifests").join(format!("{serial}.json"))
}
fn read_saved_manifest(vault: &Path, serial: i64) -> R<Loaded> {
    let path = manifest_path(vault, serial);
    require_owner_encryption(&path)?;
    load_manifest(gate::capped_read(&path, MAX_MANIFEST)?)
}
fn parse_serial(s: &str) -> R<i64> {
    let n = s.parse::<i64>().map_err(unavailable)?;
    if !(1..100000).contains(&n) || s != n.to_string() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(n)
}
fn anchor_matches(head: Option<&Verified>, prior: Option<&Verified>) -> bool {
    match (head, prior) {
        (None, None) => true,
        (Some(a), Some(b)) => a.receipt.serial == b.receipt.serial && a.digest == b.digest,
        _ => false,
    }
}
fn anchor_progress(head: Option<&Verified>, prior: Option<&Verified>, b: &Loaded) -> R<()> {
    if anchor_matches(head, prior) {
        return Ok(());
    }
    let p = prior.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    // Only the exact just-signed immutable bundle may recover a power loss
    // between receipt publication and independent anchor advancement.
    if p.receipt.serial != head.map_or(1, |h| h.receipt.serial + 1)
        || p.receipt.previous_receipt_sha256 != head.map(|h| hex_string(&h.digest))
        || head.is_some_and(|h| h.store != p.store)
        || !receipt_matches(&p.receipt, b)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn check_vault_layout(vault: &Path) -> R<()> {
    gate::private_root(vault)?;
    require_owner_encryption(vault)?;
    let required = BTreeSet::from([
        "archives".to_owned(),
        "receipts".to_owned(),
        "manifests".to_owned(),
        "incoming".to_owned(),
        "ledger.pub".to_owned(),
    ]);
    let present = names(vault)?;
    let optional = [
        "vault.lock",
        ANCHOR_BINDING,
        "latest.anchored.json",
        "latest.receipt.json",
    ];
    if !required.is_subset(&present)
        || present
            .iter()
            .any(|n| !required.contains(n) && !optional.contains(&n.as_str()))
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    for d in ["archives", "receipts", "manifests", "incoming"] {
        gate::private_root(&vault.join(d))?;
        require_owner_encryption(&vault.join(d))?;
    }
    for f in [
        "ledger.pub",
        "vault.lock",
        ANCHOR_BINDING,
        "latest.anchored.json",
        "latest.receipt.json",
    ] {
        if present.contains(f) {
            gate::regular(&vault.join(f))?;
            require_owner_encryption(&vault.join(f))?;
        }
    }
    Ok(())
}
fn verify_incoming_layout(
    vault: &Path,
    prior: Option<&Verified>,
    candidate: Option<&Loaded>,
) -> R<()> {
    let incoming = vault.join("incoming");
    for name in names(&incoming)? {
        let serial = parse_serial(&name)?;
        let dir = incoming.join(&name);
        gate::private_root(&dir)?;
        require_owner_encryption(&dir)?;
        let present = names(&dir)?;
        if present.is_empty() {
            let b = candidate.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            if b.manifest.serial != serial || prior.is_some_and(|p| serial <= p.receipt.serial) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            prospective(b, prior, i64::MAX)?;
            continue;
        }
        let b = read_bundle(&dir)?;
        if b.manifest.serial != serial {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        require_owner_encryption(&dir.join("manifest.json"))?;
        if prior.is_some_and(|p| serial <= p.receipt.serial) {
            if read_saved_manifest(vault, serial)?.digest != b.digest {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            verify_bundle_files(&dir, &b, true)?;
        } else {
            prospective(&b, prior, i64::MAX)?;
            if let Some(expected) = candidate
                && expected.digest != b.digest
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let present = names(&dir)?;
            if !present.contains("manifest.json") || !present.is_subset(&bundle_names(&b.manifest))
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            if let Some(c) = &b.manifest.new_chunk {
                let file = dir.join(archive_name(c));
                if present.contains(&archive_name(c)) {
                    gate::regular(&file)?;
                    require_owner_encryption(&file)?;
                    let len = std::fs::metadata(&file).map_err(unavailable)?.len();
                    if len > gate::CAP {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    if len > 0
                        && verify_archive(&file, c, &b.manifest.store_id, true).is_err()
                        && !candidate.is_some_and(|expected| expected.digest == b.digest)
                    {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                }
            }
        }
    }
    Ok(())
}
fn verify_vault_history(
    vault: &Path,
    public: [u8; 32],
    now: i64,
    candidate: Option<&Loaded>,
) -> R<Option<Verified>> {
    check_vault_layout(vault)?;
    if vault_public(vault)? != public {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut serials = Vec::new();
    for name in names(&vault.join("receipts"))? {
        let serial = parse_serial(
            name.strip_suffix(".json")
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        )?;
        serials.push(serial);
    }
    serials.sort_unstable();
    if serials.iter().copied().ne(1..=serials.len() as i64) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut prior = None;
    for serial in serials {
        let path = receipt_path(vault, serial);
        require_owner_encryption(&path)?;
        let bytes = gate::capped_read(&path, MAX_MANIFEST)?;
        let v = gate::verify_envelope_mode(&bytes, public, now, false)?;
        let b = read_saved_manifest(vault, serial)?;
        if v.receipt.serial != serial || !receipt_matches(&v.receipt, &b) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        prospective(&b, prior.as_ref(), v.receipt.verified_ms)?;
        prior = Some(v);
    }
    let length = prior.as_ref().map_or(0, |p| p.receipt.serial);
    let expected_manifest: BTreeSet<_> = (1..=length).map(|n| format!("{n}.json")).collect();
    let expected_archive: BTreeSet<_> = prior
        .as_ref()
        .map(|p| p.receipt.archive_chain.iter().map(archive_name).collect())
        .unwrap_or_default();
    let actual_manifest = names(&vault.join("manifests"))?;
    let actual_archive = names(&vault.join("archives"))?;
    if !expected_manifest.is_subset(&actual_manifest)
        || !expected_archive.is_subset(&actual_archive)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // A crash before publishing a receipt can leave only the exact candidate's
    // immutable aggregate and manifest. Generic verification/restore refuses
    // this one-ahead state; signing the identical bundle may finish it.
    if actual_manifest != expected_manifest || actual_archive != expected_archive {
        let b = candidate.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        prospective(b, prior.as_ref(), now)?;
        let extra_m: BTreeSet<_> = actual_manifest
            .difference(&expected_manifest)
            .cloned()
            .collect();
        let extra_a: BTreeSet<_> = actual_archive
            .difference(&expected_archive)
            .cloned()
            .collect();
        let expected_m = BTreeSet::from([format!("{}.json", b.manifest.serial)]);
        let expected_a: BTreeSet<_> = b.manifest.new_chunk.iter().map(archive_name).collect();
        if !extra_m.is_subset(&expected_m) || !extra_a.is_subset(&expected_a) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if !extra_m.is_empty() && read_saved_manifest(vault, b.manifest.serial)?.digest != b.digest
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if let Some(c) = &b.manifest.new_chunk
            && !extra_a.is_empty()
        {
            verify_archive(
                &vault.join("archives").join(archive_name(c)),
                c,
                &b.manifest.store_id,
                true,
            )?;
        }
    }
    if let Some(last) = &prior {
        for c in &last.receipt.archive_chain {
            verify_archive(
                &vault.join("archives").join(archive_name(c)),
                c,
                &last.receipt.store_id,
                true,
            )?;
        }
    }
    for pointer in ["latest.receipt.json", "latest.anchored.json"] {
        let p = vault.join(pointer);
        if !names(vault)?.contains(pointer) {
            continue;
        }
        let v = if pointer == "latest.receipt.json" {
            gate::verify_envelope_mode(&gate::capped_read(&p, MAX_MANIFEST)?, public, now, false)?
        } else {
            let (state, v) = read_anchor(&p, public, now)?;
            let (binding, b) = read_anchor(&vault.join(ANCHOR_BINDING), public, now)?;
            if b.is_some() || binding.anchor_id != state.anchor_id {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            v.ok_or(StatusCode::SERVICE_UNAVAILABLE)?
        };
        if v.receipt.serial > length
            || gate::verify_envelope_mode(
                &gate::capped_read(&receipt_path(vault, v.receipt.serial), MAX_MANIFEST)?,
                public,
                now,
                false,
            )?
            .digest
                != v.digest
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    verify_incoming_layout(vault, prior.as_ref(), candidate)?;
    Ok(prior)
}
fn write_exact(path: &Path, bytes: &[u8]) -> R<()> {
    let parent = path.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if names(parent)?.contains(name) {
        require_owner_encryption(path)?;
        if gate::capped_read(path, MAX_MANIFEST)? != bytes {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else {
        fresh_file(path, bytes)?;
        require_owner_encryption(path)?;
    }
    Ok(())
}
fn reserve_incoming(vault: &Path, b: &Loaded) -> R<PathBuf> {
    let parent = vault.join("incoming");
    let dir = parent.join(b.manifest.serial.to_string());
    if !names(&parent)?.contains(&b.manifest.serial.to_string()) {
        private_new_dir(&dir)?;
    }
    gate::private_root(&dir)?;
    require_owner_encryption(&dir)?;
    let present = names(&dir)?;
    if !present.is_subset(&bundle_names(&b.manifest)) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    write_exact(&dir.join("manifest.json"), &b.bytes)?;
    if let Some(c) = &b.manifest.new_chunk {
        let name = archive_name(c);
        let p = dir.join(&name);
        if !names(&dir)?.contains(&name) {
            let f = create_private_file(&p)?;
            require_owner_encryption(&p)?;
            f.sync_all().map_err(unavailable)?;
        } else {
            gate::regular(&p)?;
            require_owner_encryption(&p)?;
            let len = std::fs::metadata(&p).map_err(unavailable)?.len();
            if len > gate::CAP {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            if len == 0 || verify_archive(&p, c, &b.manifest.store_id, true).is_err() {
                // Only exact next-serial candidate, already validated against
                // anchored history by caller. Signed historical slots were
                // verified in full before reserve_incoming is reachable.
                // Unlink only this expected private duplicate; never truncate
                // an existing inode that could alias another protected file.
                std::fs::remove_file(&p).map_err(unavailable)?;
                let f = create_private_file(&p)?;
                require_owner_encryption(&p)?;
                f.sync_all().map_err(unavailable)?;
            }
        }
    }
    sync_dir(&dir)?;
    Ok(dir)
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
    let _vault_guard = acquire_vault(vault)?;
    recover_owner_publications(vault, Some(anchor))?;
    let public: [u8; 32] = key.public_key().as_ref().try_into().map_err(unavailable)?;
    let incoming = gate::private_root(&vault.join("incoming"))?;
    let dir = gate::private_root(bundle)?;
    let b = read_bundle(&dir)?;
    if dir.parent() != Some(incoming.as_path())
        || dir.file_name().and_then(|n| n.to_str()) != Some(b.manifest.serial.to_string().as_str())
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    verify_bundle_files(&dir, &b, true)?;
    let (mut state, head) = bound_anchor(vault, anchor, public, now)?;
    let prior = verify_vault_history(vault, public, now, Some(&b))?;
    anchor_progress(head.as_ref(), prior.as_ref(), &b)?;
    let signed = if prior
        .as_ref()
        .is_some_and(|p| receipt_matches(&p.receipt, &b))
    {
        // Exact signed retry already has the complete immutable archive chain.
        prior.ok_or(StatusCode::SERVICE_UNAVAILABLE)?
    } else {
        prospective(&b, prior.as_ref(), now)?;
        let m = &b.manifest;
        let r = Receipt {
            version: 2,
            store_id: m.store_id.clone(),
            serial: m.serial,
            previous_receipt_sha256: m.previous_receipt_sha256.clone(),
            verified_ms: now,
            manifest_sha256: hex_string(&b.digest),
            archive_cursor: m.archive_cursor,
            archive_chain: m.archive_chain.clone(),
        };
        let payload = serde_json::to_string(&r).map_err(unavailable)?;
        let bytes = serde_json::to_vec(&Envelope {
            signature: hex_string(key.sign(&gate::receipt_signing_bytes(&payload)).as_ref()),
            payload,
        })
        .map_err(unavailable)?;
        let verified = gate::verify_envelope(&bytes, public, now)?;
        // Publish only the validated projected aggregate and exact metadata.
        if let Some(c) = &m.new_chunk {
            let dest = vault.join("archives").join(archive_name(c));
            copy_verified(
                &dir.join(archive_name(c)),
                &dest,
                hex::<32>(&c.sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
            )?;
            verify_archive(&dest, c, &m.store_id, true)?;
        }
        write_exact(&manifest_path(vault, m.serial), &b.bytes)?;
        fresh_file(&receipt_path(vault, m.serial), &bytes)?;
        let actual = verify_vault_history(vault, public, now, None)?
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if actual.digest != verified.digest {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        actual
    };
    let receipt = gate::capped_read(&receipt_path(vault, signed.receipt.serial), MAX_MANIFEST)?;
    if gate::verify_envelope_mode(&receipt, public, now, false)?.digest != signed.digest {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    state.receipt = Some(String::from_utf8(receipt).map_err(unavailable)?);
    let anchored = sign_anchor(&state, key)?;
    atomic_replace(&anchor.join(ANCHOR_STATE), &anchored)?;
    let (_, actual) = bound_anchor(vault, anchor, public, now)?;
    if !anchor_matches(actual.as_ref(), Some(&signed)) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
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
pub(crate) fn run_vault_incoming(vault: &Path, anchor: &Path, manifest: &Path) -> R<()> {
    let _anchor_guard = acquire_anchor(vault, anchor)?;
    let _vault_guard = acquire_vault(vault)?;
    recover_owner_publications(vault, Some(anchor))?;
    require_owner_encryption(manifest)?;
    let b = load_manifest(gate::capped_read(manifest, MAX_MANIFEST)?)?;
    let public = vault_public(vault)?;
    let now = crate::now_ms();
    let (_, head) = bound_anchor(vault, anchor, public, now)?;
    let prior = verify_vault_history(vault, public, now, Some(&b))?;
    anchor_progress(head.as_ref(), prior.as_ref(), &b)?;
    if !prior
        .as_ref()
        .is_some_and(|p| receipt_matches(&p.receipt, &b))
    {
        prospective(&b, prior.as_ref(), now)?;
    }
    reserve_incoming(vault, &b)?;
    println!(
        "{}",
        json!({"incoming_serial":b.manifest.serial,"manifest_sha256":hex_string(&b.digest)})
    );
    Ok(())
}
pub(crate) fn run_offhost_sign(bundle: &Path, vault: &Path, anchor: &Path, keydir: &Path) -> R<()> {
    let r = sign_anchored(
        bundle,
        vault,
        anchor,
        &read_key(keydir)?,
        crate::now_ms(),
        std::env::var("APP_V3_VAULT_PROTECTED").as_deref() == Ok("1"),
    )?;
    println!(
        "{}",
        json!({"verified_serial":r.receipt.serial,"archive_cursor":r.receipt.archive_cursor})
    );
    Ok(())
}
pub(crate) fn run_vault_gc(vault: &Path) -> R<()> {
    let _guard = acquire_vault(vault)?;
    recover_owner_publications(vault, None)?;
    // Aggregate-only archive history has no TTL. This verifies, never deletes.
    verify_vault_history(vault, vault_public(vault)?, crate::now_ms(), None)?;
    Ok(())
}
fn import_inner(store: &PilotStore, receipt_file: &Path, now: i64) -> R<()> {
    let _lease = store.acquire()?;
    let bytes = gate::capped_read(receipt_file, MAX_ANCHOR)?;
    let (_, v) = store.verify_anchor_transport(&bytes, now, false)?;
    let v = v.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let mut st = local_open(&store.stage())?;
    let rg = local_open(&store.registry())?;
    erase::require_idle(&st, &rg)?;
    let (lineage, cursor, last, _sealed) = store.identity(&rg, &st)?;
    if v.store != lineage || v.receipt.archive_cursor < cursor {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let previous = store.historical_receipt(now)?;
    let current = export_dirs(store.root())?;
    if let Some(dir) = current.first() {
        let b = read_bundle(dir)?;
        if !receipt_matches(&v.receipt, &b) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if previous.as_ref().is_some_and(|p| p.digest == v.digest) {
            if gate::capped_read(&store.root().join("receipt.json"), MAX_ANCHOR)? != bytes {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            verify_acknowledged_bundle(dir, &b)?;
        } else {
            verify_bundle_files(dir, &b, false)?;
            prospective(&b, previous.as_ref(), now)?;
            let today = now.div_euclid(DAY);
            if v.receipt.archive_cursor > cursor {
                // The owner could have downloaded this exact verified
                // projection before retention, suspended, and signed after
                // the deadline. Prove the existing immutable binding first.
                // Independent raw expiry still runs; no new source data is
                // exported, and a genuine sticky fault is never cleared.
                proof_from_signed_pending(store, &st, &v)?;
                if has_overdue_candidates(&st, today)? {
                    // This pass intentionally reports an error when it
                    // discarded exact candidates and set the sticky hold.
                    let _ = expire_stuck_candidates(&mut st, today);
                    checkpoint_secure(&st)?;
                    if has_overdue_candidates(&st, today)? {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    proof_from_signed_pending(store, &st, &v)?;
                }
            } else {
                require_retention_safe(&st)?;
                if has_overdue_candidates(&st, today)? {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
            }
        }
    } else {
        // Lost ACK after cleanup: only re-import the exact already committed
        // outer anchored bytes; never admit a new receipt without its manifest.
        if !previous.as_ref().is_some_and(|p| p.digest == v.digest)
            || gate::capped_read(&store.root().join("receipt.json"), MAX_ANCHOR)? != bytes
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    if v.receipt.archive_cursor == cursor {
        if v.last_archive_digest.as_ref().map(|x| x.as_slice()) != last.as_deref() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    } else {
        proof_from_signed_pending(store, &st, &v)?;
    }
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
pub(crate) fn run_import_receipt(root: &Path, path: &Path) -> R<()> {
    import_inner(&PilotStore::open(root)?, path, crate::now_ms())
}
fn ack_tombstone(root: &Path, r: &Receipt, digest: [u8; 32]) -> PathBuf {
    root.join(format!(
        ".acknowledged-export-{}-{}",
        r.serial,
        hex_string(&digest)
    ))
}
fn finish_ack_tombstone(root: &Path, r: &Receipt, digest: [u8; 32]) -> R<()> {
    let p = ack_tombstone(root, r, digest);
    // Only the exact digest-named directory created by the verified atomic
    // cleanup rename is accepted, never an arbitrarily selected directory.
    for name in names(root)? {
        if name.starts_with(".acknowledged-export-") && root.join(name) != p {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    if !p.exists() {
        return Ok(());
    }
    let p = gate::private_root(&p)?;
    let present = names(&p)?;
    if !present.is_empty() {
        let b = read_bundle(&p)?;
        if !receipt_matches(r, &b) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        verify_acknowledged_bundle(&p, &b)?;
        if let Some(c) = &b.manifest.new_chunk
            && present.contains(&archive_name(c))
        {
            std::fs::remove_file(p.join(archive_name(c))).map_err(unavailable)?;
            sync_dir(&p)?;
        }
        std::fs::remove_file(p.join("manifest.json")).map_err(unavailable)?;
        sync_dir(&p)?;
    }
    std::fs::remove_dir(&p).map_err(unavailable)?;
    sync_dir(root)
}
fn clean_export_inner(store: &PilotStore, path: &Path, now: i64) -> R<()> {
    let _lease = store.acquire()?;
    let root = store.root();
    if !path.is_absolute()
        || std::fs::canonicalize(path.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)
            .map_err(unavailable)?
            != root
        || !path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .starts_with("export-")
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let p = root.join(path.file_name().ok_or(StatusCode::SERVICE_UNAVAILABLE)?);
    let current = export_dirs(root)?;
    let ack = store
        .historical_receipt(now)?
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let mut st = local_open(&store.stage())?;
    let rg = local_open(&store.registry())?;
    erase::require_idle(&st, &rg)?;
    if !reconcile_receipt(store, &rg, &mut st, now)?.is_some_and(|v| v.digest == ack.digest) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let tomb = ack_tombstone(root, &ack.receipt, ack.digest);
    if current.is_empty() {
        // Retry after rename but before removing the exact tombstone.
        if !tomb.exists() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        return finish_ack_tombstone(root, &ack.receipt, ack.digest);
    }
    if current.as_slice() != [p.clone()] || tomb.exists() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let b = read_bundle(&p)?;
    if !receipt_matches(&ack.receipt, &b) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    verify_acknowledged_bundle(&p, &b)?;
    std::fs::rename(&p, &tomb).map_err(unavailable)?;
    sync_dir(root)?;
    finish_ack_tombstone(root, &ack.receipt, ack.digest)
}
pub(crate) fn run_clean_export(root: &Path, path: &Path) -> R<()> {
    clean_export_inner(&PilotStore::open(root)?, path, crate::now_ms())
}
fn acquire_restore_parent(parent: &Path) -> R<std::fs::File> {
    let parent = gate::private_root(parent)?;
    let path = parent.join("aggregate-restore.lock");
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
fn restore_anchored(
    vault: &Path,
    anchor: &Path,
    root: &Path,
    public: [u8; 32],
    now: i64,
    test_mode: bool,
) -> R<()> {
    let _anchor_guard = acquire_anchor(vault, anchor)?;
    let _vault_guard = acquire_vault(vault)?;
    recover_owner_publications(vault, Some(anchor))?;
    if !root.is_absolute() || root.file_name().is_none() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let parent = gate::private_root(root.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)?;
    require_owner_encryption(&parent)?;
    let target = parent.join(root.file_name().ok_or(StatusCode::SERVICE_UNAVAILABLE)?);
    separate_roots(&target, &gate::private_root(vault)?)?;
    separate_roots(&target, &gate::private_root(anchor)?)?;
    let _parent_guard = acquire_restore_parent(&parent)?;
    if names(&parent)?.contains(
        target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
    ) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let (state, expected) = bound_anchor(vault, anchor, public, now)?;
    let latest =
        verify_vault_history(vault, public, now, None)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if !anchor_matches(expected.as_ref(), Some(&latest)) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let anchor_id = hex::<16>(&state.anchor_id).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let mut total = 16 * 1024 * 1024u64; // reserve fresh empty DB metadata and guards
    for c in &latest.receipt.archive_chain {
        total = total
            .checked_add(verify_archive(
                &vault.join("archives").join(archive_name(c)),
                c,
                &latest.receipt.store_id,
                true,
            )?)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    }
    if total > gate::CAP {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if !test_mode {
        PilotStore::restore_volume(&parent, public, anchor_id, total)?;
    }
    let mut nonce = [0u8; 16];
    SystemRandom::new().fill(&mut nonce).map_err(unavailable)?;
    let q = parent.join(format!("restore-pending-{}", hex_string(&nonce)));
    // New source DBs are initialized locally, never restored or copied from PC.
    run_init(&q)?;
    require_owner_encryption(&q)?;
    fresh_file(
        &q.join(RESTORE_MARKER),
        b"aggregate-only recovery in progress\n",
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
    let d = archive_dir(&store)?;
    for c in &latest.receipt.archive_chain {
        let dest = d.join(archive_name(c));
        copy_verified(
            &vault.join("archives").join(archive_name(c)),
            &dest,
            hex::<32>(&c.sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        )?;
        verify_archive(&dest, c, &latest.receipt.store_id, false)?;
    }
    let outer = gate::capped_read(&anchor.join(ANCHOR_STATE), MAX_ANCHOR)?;
    if !gate::verify_anchor_state(&outer, public, now, false)?
        .1
        .is_some_and(|v| v.digest == latest.digest)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let lease = store.acquire()?;
    let mut st = local_open(&store.stage())?;
    let mut rg = local_open(&store.registry())?;
    recover_aggregate_state(&mut st, &mut rg, &latest, now)?;
    fresh_file(&q.join("receipt.json"), &outer)?;
    if !reconcile_receipt(&store, &rg, &mut st, now)?.is_some_and(|v| v.digest == latest.digest) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    store.postcheck()?;
    checkpoint_secure(&st)?;
    checkpoint_secure(&rg)?;
    drop(st);
    drop(rg);
    drop(lease);
    drop(store);
    // Keep the quarantine non-serving through atomic rename. PENDING.json
    // is recognized by the configured intake guard before and after promotion.
    sync_dir(&q)?;
    if names(&parent)?.contains(
        target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
    ) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    std::fs::rename(&q, &target).map_err(unavailable)?;
    sync_dir(&parent)?;
    std::fs::remove_file(target.join("PENDING.json")).map_err(unavailable)?;
    sync_dir(&target)?;
    Ok(())
}
pub(crate) fn run_restore(vault: &Path, anchor: &Path, root: &Path, public_hex: &str) -> R<()> {
    let public = hex::<32>(public_hex).ok_or(StatusCode::BAD_REQUEST)?;
    restore_anchored(vault, anchor, root, public, crate::now_ms(), false)
}

#[cfg(test)]
fn transfer_bundle(source: &Path, vault: &Path) -> R<PathBuf> {
    let b = read_bundle(source)?;
    let dir = reserve_incoming(vault, &b)?;
    if let Some(c) = &b.manifest.new_chunk {
        // Test transport only: the source directory already passed inspection;
        // simulate a binary stream to the exact reserved aggregate file.
        let dest = dir.join(archive_name(c));
        let bytes = gate::capped_read(&source.join(archive_name(c)), gate::CAP as usize)?;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(dest)
            .map_err(unavailable)?;
        f.write_all(&bytes).map_err(unavailable)?;
        f.sync_all().map_err(unavailable)?;
    }
    verify_bundle_files(&dir, &b, true)?;
    Ok(dir)
}
/// Test-binary-only virtual seal clock on a real VPS dedicated synthetic
/// root. No process clock change, no live database or public socket. The
/// current actual owner signature is used for the nonempty archive transfer;
/// only the initial empty bootstrap is signed with this bounded virtual time.
#[cfg(all(test, unix))]
#[test]
#[ignore = "actual dedicated synthetic aggregate source, not a production command"]
fn actual_dedicated_synthetic_archive() {
    let root = actual_qa_root("/srv/tarkov-app-v3/synthetic");
    let store = PilotStore::open(&root).unwrap();
    let actual = crate::now_ms();
    let actual_day = actual.div_euclid(DAY);
    let eligible = actual_day - GRACE - 1;
    let week_end = eligible - (eligible + 4).rem_euclid(7);
    let virtual_day = week_end + GRACE + 1;
    let phase = std::env::var("APP_V3_ACTUAL_QA_PHASE").expect("bootstrap or seed");
    let virtual_now = if phase == "bootstrap" {
        virtual_day * DAY + actual.rem_euclid(DAY).saturating_sub(10000)
    } else {
        std::env::var("APP_V3_QA_VIRTUAL_MS")
            .expect("exact bootstrap clock")
            .parse::<i64>()
            .unwrap()
    };
    assert!((actual - 8 * DAY..=actual).contains(&virtual_now));
    assert_eq!(virtual_now.div_euclid(DAY), virtual_day);
    let dest = root.join("export-ssh");
    if phase == "bootstrap" {
        let b = export_inner(&store, &dest, virtual_now).unwrap();
        assert_eq!(b.manifest.serial, 1);
        assert!(b.manifest.new_chunk.is_none());
        println!("V3_SYNTHETIC_ARCHIVE_BOOTSTRAP virtual_ms={virtual_now}");
        return;
    }
    assert_eq!(phase, "seed");
    {
        let _lease = store.acquire().unwrap();
        let mut st = local_open(&store.stage()).unwrap();
        let mut rg = local_open(&store.registry()).unwrap();
        assert!(!dest.exists());
        let prior = reconcile_receipt(&store, &rg, &mut st, actual)
            .unwrap()
            .unwrap();
        assert_eq!(prior.receipt.serial, 1);
        assert_eq!(prior.receipt.archive_cursor, -1);
        assert!(prior.receipt.verified_ms <= virtual_now);
        assert_eq!(
            st.query_row("SELECT count(*) FROM staged_events", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            rg.query_row("SELECT count(*) FROM registrations", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(totals(&st).0, 0);
        assert!(pending_archive(&st).unwrap().is_none());
        erase::require_idle(&st, &rg).unwrap();
        let sample = week_period(week_end).first;
        st.execute("UPDATE sealed_watermark SET day=?1", [sample - 1])
            .unwrap();
        for i in 1..=5u8 {
            activity(&mut rg, cred(i), sample, true, true).unwrap();
            submit(
                &mut st,
                cred(i),
                packet(i, 1, sample, "customs", Some(2)),
                sample,
                &[],
            )
            .unwrap();
        }
        finalize(&mut st, virtual_day).unwrap();
        prepare_archive_file(&mut st, virtual_day, 5, &archive_dir(&store).unwrap()).unwrap();
    }
    let b = export_inner(&store, &dest, virtual_now + 1).unwrap();
    assert_eq!(b.manifest.serial, 2);
    assert!(b.manifest.new_chunk.is_some());
    println!(
        "V3_SYNTHETIC_ARCHIVE_PREPARED cursor={}",
        b.manifest.archive_cursor
    );
}
/// Windows counterpart: exact native archive authority and EFS protection,
/// synthetic empty bootstrap signed at the bounded source test clock, no raw
/// vault or personal data. All later signatures use the ordinary native CLI.
#[cfg(all(test, windows))]
#[test]
#[ignore = "owner synthetic v2 bootstrap only, never production vault"]
fn actual_owner_synthetic_aggregate_bootstrap() {
    assert_eq!(std::env::var("APP_V3_ACTUAL_QA").as_deref(), Ok("1"));
    let vault = PathBuf::from(std::env::var_os("APP_V3_QA_VAULT").unwrap());
    let anchor = PathBuf::from(std::env::var_os("APP_V3_QA_ANCHOR").unwrap());
    let keys = PathBuf::from(std::env::var_os("APP_V3_QA_KEYS").unwrap());
    let owner = vault.parent().unwrap();
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    assert!(vault.is_absolute() && keys.is_absolute() && anchor.is_absolute());
    assert_eq!(name(owner), "QA-AGGREGATE-ONLY-DO-NOT-USE");
    assert_eq!(
        name(owner.parent().unwrap()),
        "TarkovStats-APP-V3-Private-Owner"
    );
    assert_eq!(keys.parent(), Some(owner));
    assert_eq!(name(&keys), "keys");
    assert_eq!(name(&vault), "vault");
    assert_eq!(name(&anchor), "QA-AGGREGATE-ONLY-DO-NOT-USE");
    assert_eq!(
        name(anchor.parent().unwrap()),
        "TarkovStats-APP-V3-Private-Anchor"
    );
    for p in [&vault, &anchor, &keys] {
        require_owner_encryption(p).unwrap();
    }
    let incoming = vault.join("incoming").join("1");
    let b = read_bundle(&incoming).unwrap();
    assert_eq!(b.manifest.serial, 1);
    assert!(b.manifest.new_chunk.is_none() && b.manifest.archive_chain.is_empty());
    let now = crate::now_ms();
    let virtual_now: i64 = std::env::var("APP_V3_QA_VIRTUAL_MS")
        .unwrap()
        .parse()
        .unwrap();
    assert!((now - 8 * DAY..=now).contains(&virtual_now));
    let key = read_key(&keys).unwrap();
    let r = sign_anchored(&incoming, &vault, &anchor, &key, virtual_now, true).unwrap();
    assert_eq!(r.receipt.serial, 1);
    println!("V3_SYNTHETIC_AGGREGATE_BOOTSTRAP_SIGNED");
}
#[test]
fn aggregate_only_chain_ack_and_fresh_recovery() {
    let mut nonce = [0u8; 16];
    SystemRandom::new().fill(&mut nonce).unwrap();
    let base = std::env::temp_dir().join(format!("v3-aggregate-only-{}", hex_string(&nonce)));
    private_new_dir(&base).unwrap();
    let base = gate::private_root(&base).unwrap();
    let server = base.join("server");
    let keys = base.join("keys");
    let vault = base.join("vault");
    let anchor = base.join("anchor");
    run_init(&server).unwrap();
    run_keygen(&keys).unwrap();
    run_vault_init(&vault, &keys).unwrap();
    fresh_file(
        &server.join("ledger.pub"),
        &gate::capped_read(&keys.join("ledger.pub"), 128).unwrap(),
    )
    .unwrap();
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
    let b1 = server.join("export-first");
    private_new_dir(&b1).unwrap(); // crash directly after mkdir
    fresh_file(
        &b1.join(".pending-11111111111111111111111111111111"),
        b"partial manifest",
    )
    .unwrap();
    assert!(gc_exports(&server, now).is_ok());
    let m1 = export_inner(&store, &b1, now).unwrap();
    assert_eq!(
        names(&b1).unwrap(),
        BTreeSet::from(["manifest.json".to_owned()])
    );
    assert_eq!(m1.manifest.serial, 1);
    assert!(m1.manifest.archive_chain.is_empty());
    assert_eq!(export_inner(&store, &b1, now).unwrap().digest, m1.digest);
    assert!(export_inner(&store, &server.join("export-other"), now).is_err());
    let incoming = transfer_bundle(&b1, &vault).unwrap();
    let first = sign_anchored(&incoming, &vault, &anchor, &key, now + 1, true).unwrap();
    assert_eq!(first.receipt.manifest_sha256, hex_string(&m1.digest));
    assert!(clean_export_inner(&store, &b1, now + 1).is_err());
    assert!(import_inner(&store, &receipt_path(&vault, 1), now + 2).is_err());
    let old_anchor = gate::capped_read(&anchor.join(ANCHOR_STATE), MAX_ANCHOR).unwrap();
    import_inner(&store, &vault.join("latest.anchored.json"), now + 2).unwrap();
    clean_export_inner(&store, &b1, now + 2).unwrap();
    import_inner(&store, &vault.join("latest.anchored.json"), now + 3).unwrap();
    assert!(export_inner(&store, &server.join("export-no-heartbeat"), now + 3).is_err());
    let today = now.div_euclid(DAY);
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
    // Actual source-only sensitive bytes, not guessed values. The physical
    // transferred files/signatures/manifest must contain none of them, in
    // either binary or their exact hex encoding.
    let source_markers: Vec<Vec<u8>> = {
        let mut out = vec![];
        let mut q = st
            .prepare("SELECT event_id,day_slot,week_slot,fingerprint FROM staged_events LIMIT 1")
            .unwrap();
        let mut rows = q.query([]).unwrap();
        let row = rows.next().unwrap().unwrap();
        for col in 0..4 {
            out.push(row.get::<_, Vec<u8>>(col).unwrap());
        }
        let mut q = st.prepare("SELECT secret FROM period_keys").unwrap();
        for row in q.query_map([], |r| r.get::<_, Vec<u8>>(0)).unwrap() {
            out.push(row.unwrap());
        }
        let mut q = rg
            .prepare("SELECT credential_id,hash FROM registrations LIMIT 1")
            .unwrap();
        let mut rows = q.query([]).unwrap();
        let row = rows.next().unwrap().unwrap();
        out.push(row.get::<_, Vec<u8>>(0).unwrap());
        out.push(row.get::<_, Vec<u8>>(1).unwrap());
        out
    };
    let event_day = today - GRACE + 2;
    let week_end = event_day + 6 - (event_day + 3) % 7;
    let later = (week_end + GRACE + 1) * DAY + now.rem_euclid(DAY);
    finalize(&mut st, later.div_euclid(DAY)).unwrap();
    prepare_archive_file(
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
    // Manifest-only and old chunk-only after interrupted publication both
    // reconstruct from the exact native prepared projection.
    let chunk_name = archive_name(m2.manifest.new_chunk.as_ref().unwrap());
    std::fs::remove_file(b2.join(&chunk_name)).unwrap();
    assert!(gc_exports(&server, later).is_ok());
    assert_eq!(export_inner(&store, &b2, later).unwrap().digest, m2.digest);
    std::fs::remove_file(b2.join("manifest.json")).unwrap();
    assert!(gc_exports(&server, later).is_ok());
    assert_eq!(export_inner(&store, &b2, later).unwrap().digest, m2.digest);
    let chunk = m2.manifest.new_chunk.as_ref().unwrap();
    // A complete transport copy cannot substitute for the current native
    // prepared tuple. Refuse even a perfectly intact stale export when the
    // local immutable binding is missing or differs.
    {
        let st = local_open(&store.stage()).unwrap();
        let saved = pending_archive(&st).unwrap().unwrap();
        st.execute(
            "UPDATE archive_prepared SET logical_digest=zeroblob(32)",
            [],
        )
        .unwrap();
        assert!(export_inner(&store, &b2, later).is_err());
        st.execute(
            "UPDATE archive_prepared SET logical_digest=?1",
            [saved.4.as_slice()],
        )
        .unwrap();
        assert_eq!(export_inner(&store, &b2, later).unwrap().digest, m2.digest);
    }
    assert_eq!(
        names(&b2).unwrap(),
        BTreeSet::from(["manifest.json".to_owned(), archive_name(chunk)])
    );
    // A raw/unknown file in the bundle must cause a refusal, never be exported.
    fresh_file(&b2.join("stage.db"), b"synthetic reject").unwrap();
    assert!(verify_bundle_files(&b2, &m2, false).is_err());
    assert!(gc_exports(&server, later).is_err());
    std::fs::remove_file(b2.join("stage.db")).unwrap();
    let reserved = reserve_incoming(&vault, &m2).unwrap();
    std::fs::write(
        reserved.join(archive_name(chunk)),
        b"interrupted projected transfer",
    )
    .unwrap();
    assert!(verify_vault_history(&vault, public, later, Some(&m2)).is_ok());
    assert!(verify_vault_history(&vault, public, later, None).is_err());
    reserve_incoming(&vault, &m2).unwrap();
    assert_eq!(
        std::fs::metadata(reserved.join(archive_name(chunk)))
            .unwrap()
            .len(),
        0
    );
    // Existing test transfer helper expects empty reservation.
    let inc2 = transfer_bundle(&b2, &vault).unwrap();
    // Real distributed interruption: the exact projected bytes arrived before
    // the deadline, but the owner was suspended through raw candidate expiry.
    // No new transfer is allowed; raw candidates are scrubbed, the existing
    // immutable aggregate-only proof remains to accept precisely a late ACK.
    let late = (week_end + GRACE + 3) * DAY + now.rem_euclid(DAY);
    assert!(export_inner(&store, &b2, late).is_err());
    {
        let mut st = local_open(&store.stage()).unwrap();
        let saved = pending_archive(&st).unwrap().unwrap();
        assert!(has_overdue_candidates(&st, late.div_euclid(DAY)).unwrap());
        assert!(expire_stuck_candidates(&mut st, late.div_euclid(DAY)).is_err());
        assert!(!has_overdue_candidates(&st, late.div_euclid(DAY)).unwrap());
        assert_eq!(totals(&st).0, 0);
        assert_eq!(pending_archive(&st).unwrap(), Some(saved));
        assert!(require_retention_safe(&st).is_err());
    }
    assert!(export_inner(&store, &b2, late).is_err());
    let immutable = vault.join("archives").join(archive_name(chunk));
    copy_verified(
        &inc2.join(archive_name(chunk)),
        &immutable,
        hex::<32>(&chunk.sha256).unwrap(),
    )
    .unwrap();
    write_exact(&manifest_path(&vault, 2), &m2.bytes).unwrap();
    assert!(verify_vault_history(&vault, public, later, None).is_err());
    // Interrupted temp files in protected owner publication namespaces.
    for dir in [
        &vault,
        &vault.join("archives"),
        &vault.join("manifests"),
        &vault.join("receipts"),
        &inc2,
        &anchor,
    ] {
        fresh_file(
            &dir.join(".pending-22222222222222222222222222222222"),
            b"interrupted synthetic publication",
        )
        .unwrap();
    }
    let second = sign_anchored(&inc2, &vault, &anchor, &key, late + 1, true).unwrap();
    assert_eq!(second.receipt.serial, 2);
    assert_eq!(second.receipt.manifest_sha256, hex_string(&m2.digest));
    for p in [
        inc2.join("manifest.json"),
        inc2.join(archive_name(chunk)),
        immutable.clone(),
        manifest_path(&vault, 2),
        receipt_path(&vault, 2),
        vault.join("latest.anchored.json"),
        anchor.join(ANCHOR_STATE),
    ] {
        let bytes = std::fs::read(&p).unwrap();
        for marker in &source_markers {
            assert!(
                !bytes.windows(marker.len()).any(|x| x == marker.as_slice()),
                "source-only marker leaked to aggregate transfer"
            );
            let hex = hex_string(marker);
            assert!(
                !bytes.windows(hex.len()).any(|x| x == hex.as_bytes()),
                "source-only marker leaked to aggregate metadata"
            );
        }
    }

    assert_eq!(
        sign_anchored(&inc2, &vault, &anchor, &key, late + 2, true)
            .unwrap()
            .digest,
        second.digest
    );
    // A discarded stale external anchor refuses restore; identical pending
    // signed bundle can only repair the precise one-step receipt publish crash.
    atomic_replace(&anchor.join(ANCHOR_STATE), &old_anchor).unwrap();
    assert!(
        restore_anchored(
            &vault,
            &anchor,
            &base.join("stale-recovery"),
            public,
            late + 3,
            true
        )
        .is_err()
    );
    assert_eq!(
        sign_anchored(&inc2, &vault, &anchor, &key, late + 3, true)
            .unwrap()
            .digest,
        second.digest
    );
    // A genuinely signed but wrong manifest digest must not import.
    let mut wrong = second.receipt.clone();
    wrong.manifest_sha256 = "ff".repeat(32);
    let payload = serde_json::to_string(&wrong).unwrap();
    let bytes = serde_json::to_vec(&Envelope {
        signature: hex_string(key.sign(&gate::receipt_signing_bytes(&payload)).as_ref()),
        payload,
    })
    .unwrap();
    let mut wrong_anchor = bound_anchor(&vault, &anchor, public, late + 4).unwrap().0;
    wrong_anchor.receipt = Some(String::from_utf8(bytes).unwrap());
    let wrong_path = base.join("wrong-signed-manifest.json");
    fresh_file(&wrong_path, &sign_anchor(&wrong_anchor, &key).unwrap()).unwrap();
    assert!(import_inner(&store, &wrong_path, late + 4).is_err());
    import_inner(&store, &vault.join("latest.anchored.json"), late + 4).unwrap();
    {
        let mut st = local_open(&store.stage()).unwrap();
        let mut rg = local_open(&store.registry()).unwrap();
        assert!(require_retention_safe(&st).is_err());
        assert!(pending_archive(&st).unwrap().is_none());
        assert_eq!(
            store.identity(&rg, &st).unwrap().1,
            second.receipt.archive_cursor
        );
        assert!(store.admit(&mut rg, &mut st, late + 4).is_err());
        assert_eq!(totals(&st).0, 0);
    }
    // Crash during duplicate aggregate cleanup: only manifest remains. Exact
    // committed ACK retry is accepted and removes that known residual manifest.
    std::fs::remove_file(b2.join(archive_name(chunk))).unwrap();
    import_inner(&store, &vault.join("latest.anchored.json"), late + 4).unwrap();
    // Crash after atomic cleanup rename and after final manifest removal.
    let tomb = ack_tombstone(&server, &second.receipt, second.digest);
    std::fs::rename(&b2, &tomb).unwrap();
    std::fs::remove_file(tomb.join("manifest.json")).unwrap();
    clean_export_inner(&store, &b2, late + 4).unwrap();
    assert!(!tomb.exists());
    let restored = base.join("recovery");
    restore_anchored(&vault, &anchor, &restored, public, late + 5, true).unwrap();
    let fresh = PilotStore::open_for_test_with_anchor(&restored, anchor_id).unwrap();
    let st = local_open(&fresh.stage()).unwrap();
    let rg = local_open(&fresh.registry()).unwrap();
    assert_eq!(
        st.query_row("SELECT count(*) FROM staged_events", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        rg.query_row("SELECT count(*) FROM registrations", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        fresh.identity(&rg, &st).unwrap().1,
        second.receipt.archive_cursor
    );
    assert_eq!(
        digest_file(&archive_dir(&fresh).unwrap().join(archive_name(chunk))).unwrap(),
        hex::<32>(&chunk.sha256).unwrap()
    );
    // Tampered manifest bytes fail exact receipt binding, even if parse-valid.
    let mut bad = m2.bytes.clone();
    bad.push(b' ');
    let b = load_manifest(bad).unwrap();
    assert!(!receipt_matches(&second.receipt, &b));
    // Strict PC inventory refuses even a stray raw-looking file; no GC deletes it.
    fresh_file(&vault.join("stage.db"), b"synthetic reject").unwrap();
    assert!(verify_vault_history(&vault, public, late + 6, None).is_err());
    assert!(vault.join("stage.db").exists());
    drop(st);
    drop(rg);
    drop(fresh);
    drop(store);
    std::fs::remove_dir_all(&base).unwrap();
}
