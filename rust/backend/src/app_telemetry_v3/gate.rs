//! Explicit preactivation gates, private storage and signed off-host receipt.
//! No receipt is minted by the web process. Legacy v2 is never mounted.
use super::*;
use ring::signature;
use std::fs::{File, OpenOptions};
pub(super) const STAGE_ID: i64 = 0x54415637;
pub(super) const REGISTRY_ID: i64 = 0x54414337;
pub(super) const CAP: u64 = 512 * 1024 * 1024;
pub(super) const WARN: u64 = 256 * 1024 * 1024;
const REGISTRATION_STOP: u64 = 320 * 1024 * 1024;
const RECEIPT_STOP: u64 = 400 * 1024 * 1024;
// Reserve room for a bounded admitted transaction and SQLite sidecars before
// reaching either hard stop. Maintenance/retention uses the physical limit,
// never the intake thresholds.
const ENROLL_MARGIN: u64 = 4 * 1024 * 1024;
const INTAKE_MARGIN: u64 = 16 * 1024 * 1024;
fn pilot_disk_flags(used: u64) -> (bool, bool, bool) {
    (
        used >= WARN,
        used >= REGISTRATION_STOP || used.saturating_add(ENROLL_MARGIN) > REGISTRATION_STOP,
        used >= RECEIPT_STOP || used.saturating_add(INTAKE_MARGIN) > RECEIPT_STOP,
    )
}
pub(super) const RESERVE: u64 = 5 * 1024 * 1024 * 1024;
const HEADROOM: u64 = 64 * 1024 * 1024;
const GROWTH: u64 = 16 * 1024 * 1024;
const MAX_RECEIPT: usize = 1024 * 1024;
pub(super) const MAX_ANCHOR: usize = MAX_RECEIPT * 3;
const ANCHOR_DOMAIN: &[u8] = b"TarkovStats-APP-v3-independent-anchor-v1\0";
const FRESH_MS: i64 = 48 * 60 * 60 * 1000;
const DOMAIN: &[u8] = b"TarkovStats-APP-v3-offhost-receipt-v1\0";

pub(super) fn enabled() -> bool {
    std::env::var("APP_ANONYMOUS_V3_ENABLED").as_deref() == Ok("1")
        && std::env::var("APP_ANONYMOUS_V3_PILOT_APPROVED").as_deref() == Ok("1")
        && std::env::var("APP_V3_PROXY_VERIFIED").as_deref() == Ok("1")
}
pub(super) fn privacy_enabled() -> bool {
    std::env::var("APP_V3_PRIVACY_CONTACT_ENABLED").as_deref() == Ok("1")
        && std::env::var("APP_V3_PROXY_VERIFIED").as_deref() == Ok("1")
}
pub(super) fn private_root(root: &Path) -> R<PathBuf> {
    if !root.is_absolute() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let metadata = std::fs::symlink_metadata(root).map_err(unavailable)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.permissions().mode() & 0o077 != 0
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    let canonical = std::fs::canonicalize(root).map_err(unavailable)?;
    #[cfg(unix)]
    if canonical != root {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(canonical)
}
pub(super) fn regular(path: &Path) -> R<()> {
    let m = std::fs::symlink_metadata(path).map_err(unavailable)?;
    if !m.is_file() || m.file_type().is_symlink() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
pub(super) fn create_store(root: &Path) -> R<(PathBuf, PathBuf)> {
    if !root.is_absolute() || root.exists() || root.file_name().is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let parent = root.parent().ok_or(StatusCode::BAD_REQUEST)?;
    if !parent.is_dir() {
        return Err(StatusCode::BAD_REQUEST);
    }
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(root).map_err(unavailable)?;
    let root = private_root(root)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(root.join("writer.lock"))
        .map_err(unavailable)?;
    Ok((root.join("activity.db"), root.join("stage.db")))
}
pub(super) fn capped_read(path: &Path, max: usize) -> R<Vec<u8>> {
    use std::io::Read;
    regular(path)?;
    if std::fs::metadata(path).map_err(unavailable)?.len() > max as u64 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut out = Vec::new();
    File::open(path)
        .map_err(unavailable)?
        .take(max as u64 + 1)
        .read_to_end(&mut out)
        .map_err(unavailable)?;
    if out.len() > max {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(out)
}
pub(super) fn receipt_signing_bytes(payload: &str) -> Vec<u8> {
    let mut signed = DOMAIN.to_vec();
    signed.extend_from_slice(payload.as_bytes());
    signed
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Chunk {
    pub first: i64,
    pub through: i64,
    pub sha256: String,
    pub logical_sha256: String,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub version: u32,
    pub store_id: String,
    pub serial: i64,
    pub previous_receipt_sha256: Option<String>,
    pub snapshot_expires_ms: i64,
    pub protected_temporary_vault: bool,
    pub snapshot_started_ms: i64,
    pub verified_ms: i64,
    pub stage_sha256: String,
    pub registry_sha256: String,
    pub stage_bytes: u64,
    pub registry_bytes: u64,
    pub sealed_through: i64,
    pub stage_seq: i64,
    pub registry_seq: i64,
    pub archive_cursor: i64,
    pub archive_chain: Vec<Chunk>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Envelope {
    pub payload: String,
    pub signature: String,
}
#[derive(Clone)]
pub(super) struct Verified {
    pub receipt: Receipt,
    pub digest: [u8; 32],
    pub store: [u8; 16],
    pub last_archive_digest: Option<[u8; 32]>,
}
pub(super) fn verify_envelope(bytes: &[u8], public: [u8; 32], now: i64) -> R<Verified> {
    verify_envelope_mode(bytes, public, now, true)
}
pub(super) fn verify_envelope_mode(
    bytes: &[u8],
    public: [u8; 32],
    now: i64,
    fresh: bool,
) -> R<Verified> {
    if bytes.len() > MAX_RECEIPT {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(unavailable)?;
    let sig = hex::<64>(&envelope.signature).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    signature::UnparsedPublicKey::new(&signature::ED25519, public)
        .verify(&receipt_signing_bytes(&envelope.payload), &sig)
        .map_err(unavailable)?;
    let r: Receipt = serde_json::from_str(&envelope.payload).map_err(unavailable)?;
    let store = hex::<16>(&r.store_id).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if r.version != 1
        || r.serial <= 0
        || r.snapshot_started_ms <= 0
        || r.verified_ms < r.snapshot_started_ms
        || r.verified_ms > now
        || r.snapshot_expires_ms != r.snapshot_started_ms.saturating_add(FRESH_MS)
        || r.verified_ms > r.snapshot_expires_ms
        || fresh && now > r.snapshot_expires_ms
        || !r.protected_temporary_vault
        || (r.serial == 1) != r.previous_receipt_sha256.is_none()
        || r.previous_receipt_sha256
            .as_deref()
            .is_some_and(|x| hex::<32>(x).is_none())
        || r.stage_bytes == 0
        || r.registry_bytes == 0
        || r.stage_bytes > CAP
        || r.registry_bytes > CAP
        || hex::<32>(&r.stage_sha256).is_none()
        || hex::<32>(&r.registry_sha256).is_none()
        || r.sealed_through < r.archive_cursor
        || r.sealed_through > now.div_euclid(DAY)
        || r.archive_cursor < -1
        || r.stage_seq < 0
        || r.registry_seq < 0
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut next = 0i64;
    let mut last = None;
    for chunk in &r.archive_chain {
        let d = hex::<32>(&chunk.sha256).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if hex::<32>(&chunk.logical_sha256).is_none()
            || chunk.first != next
            || chunk.through < chunk.first
            || chunk.through > r.archive_cursor
            || chunk
                .through
                .checked_add(4)
                .is_none_or(|x| x.rem_euclid(7) != 0)
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        next = chunk
            .through
            .checked_add(1)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        last = Some(d);
    }
    if r.archive_cursor != next - 1 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(Verified {
        receipt: r,
        digest: Sha256::digest(bytes).into(),
        store,
        last_archive_digest: last,
    })
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AnchorState {
    pub version: u32,
    pub public_key: String,
    pub anchor_id: String,
    pub receipt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erasure: Option<super::core::erase::EraseFence>,
}
pub(super) fn anchor_message(payload: &str) -> Vec<u8> {
    let mut bytes = ANCHOR_DOMAIN.to_vec();
    bytes.extend_from_slice(payload.as_bytes());
    bytes
}
pub(super) fn verify_anchor_state(
    bytes: &[u8],
    public: [u8; 32],
    now: i64,
    fresh: bool,
) -> R<(AnchorState, Option<Verified>)> {
    if bytes.len() > MAX_ANCHOR {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(unavailable)?;
    let sig = hex::<64>(&envelope.signature).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    signature::UnparsedPublicKey::new(&signature::ED25519, public)
        .verify(&anchor_message(&envelope.payload), &sig)
        .map_err(unavailable)?;
    let state: AnchorState = serde_json::from_str(&envelope.payload).map_err(unavailable)?;
    if state.version != 1
        || hex::<32>(&state.public_key) != Some(public)
        || hex::<16>(&state.anchor_id).is_none()
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let head = state
        .receipt
        .as_ref()
        .map(|r| verify_envelope_mode(r.as_bytes(), public, now, fresh))
        .transpose()?;
    if state
        .erasure
        .as_ref()
        .is_some_and(|f| !f.valid_for(head.as_ref()))
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok((state, head))
}
#[derive(Clone)]
pub(super) struct PilotStore {
    root: PathBuf,
    public: [u8; 32],
    anchor_id: [u8; 16],
    cap: u64,
    reserve: u64,
    headroom: u64,
    reserve_root: PathBuf,
    dedicated: bool,
}
#[derive(Debug)]
pub(super) struct Usage {
    pub bytes: u64,
    pub used: u64,
    pub available: u64,
    pub storage_available: u64,
    pub warning: bool,
    pub registration_stopped: bool,
    pub receipt_stopped: bool,
}
type StoreIdentity = ([u8; 16], i64, Option<Vec<u8>>, i64);
impl PilotStore {
    pub(super) fn configured() -> R<Self> {
        if std::env::var_os("APP_TELEMETRY_DB").is_some()
            || std::env::var("APP_DESKTOP_AUTH_ENABLED").as_deref() == Ok("1")
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let root = PathBuf::from(
            std::env::var_os("APP_V3_STORAGE_ROOT").ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        );
        if root.join("PENDING.json").exists()
            || root
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("restore-pending-"))
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Self::open(&root)
    }
    pub(super) fn restore_volume(
        parent: &Path,
        public: [u8; 32],
        anchor_id: [u8; 16],
        bytes: u64,
    ) -> R<()> {
        let pinned = std::env::var("APP_V3_LEDGER_PUBLIC_KEY")
            .ok()
            .and_then(|v| hex::<32>(&v))
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let reserve = PathBuf::from(
            std::env::var_os("APP_V3_WEBSITE_RESERVE_PATH")
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        );
        if pinned != public
            || std::env::var("APP_V3_ANCHOR_ID")
                .ok()
                .and_then(|v| hex::<16>(&v))
                != Some(anchor_id)
            || !reserve.is_absolute()
            || !reserve.is_dir()
            || !(HEADROOM..=CAP).contains(&volume_total(parent)?)
            || free_space(parent).map_err(unavailable)? < bytes.saturating_add(HEADROOM)
            || free_space(&reserve).map_err(unavailable)? < RESERVE
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if std::fs::metadata(parent).map_err(unavailable)?.dev()
                == std::fs::metadata(&reserve).map_err(unavailable)?.dev()
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        Ok(())
    }
    pub(super) fn open(root: &Path) -> R<Self> {
        let public = std::env::var("APP_V3_LEDGER_PUBLIC_KEY")
            .ok()
            .and_then(|v| hex::<32>(&v))
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let reserve_root = PathBuf::from(
            std::env::var_os("APP_V3_WEBSITE_RESERVE_PATH")
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        );
        if !reserve_root.is_absolute() || !reserve_root.is_dir() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let anchor_id = std::env::var("APP_V3_ANCHOR_ID")
            .ok()
            .and_then(|v| hex::<16>(&v))
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let s = Self::open_with_key(
            root,
            public,
            anchor_id,
            std::fs::canonicalize(reserve_root).map_err(unavailable)?,
            true,
        )?;
        // A real dedicated bounded volume, not an operator string: require
        // physical capacity <= pilot cap. Its backing allocation is accounted
        // by the independent website reserve check. Default shared root fails.
        let total = volume_total(&s.root)?;
        if !(HEADROOM..=CAP).contains(&total) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if std::fs::metadata(&s.root).map_err(unavailable)?.dev()
                == std::fs::metadata(&s.reserve_root)
                    .map_err(unavailable)?
                    .dev()
            {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
        Ok(s)
    }
    fn open_with_key(
        root: &Path,
        public: [u8; 32],
        anchor_id: [u8; 16],
        reserve_root: PathBuf,
        dedicated: bool,
    ) -> R<Self> {
        let root = private_root(root)?;
        for name in ["stage.db", "activity.db", "writer.lock", "ledger.pub"] {
            regular(&root.join(name))?;
        }
        let local = capped_read(&root.join("ledger.pub"), 128)?;
        let local = hex::<32>(std::str::from_utf8(&local).map_err(unavailable)?.trim())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if local != public {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(Self {
            root,
            public,
            anchor_id,
            cap: CAP,
            reserve: RESERVE,
            headroom: HEADROOM,
            reserve_root,
            dedicated,
        })
    }
    #[cfg(test)]
    pub(super) fn open_for_test(root: &Path) -> R<Self> {
        Self::open_for_test_with_anchor(root, [0xad; 16])
    }
    #[cfg(test)]
    pub(super) fn open_for_test_with_anchor(root: &Path, anchor_id: [u8; 16]) -> R<Self> {
        let key = capped_read(&root.join("ledger.pub"), 128)?;
        let public = hex::<32>(std::str::from_utf8(&key).map_err(unavailable)?.trim())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let mut s = Self::open_with_key(root, public, anchor_id, root.to_path_buf(), false)?;
        s.cap = 32 * 1024 * 1024;
        s.reserve = 0;
        s.headroom = 2 * 1024 * 1024;
        Ok(s)
    }
    pub(super) fn root(&self) -> &Path {
        &self.root
    }
    pub(super) fn registry(&self) -> PathBuf {
        self.root.join("activity.db")
    }
    pub(super) fn stage(&self) -> PathBuf {
        self.root.join("stage.db")
    }
    pub(super) fn acquire(&self) -> R<File> {
        let p = self.root.join("writer.lock");
        regular(&p)?;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&p)
            .map_err(unavailable)?;
        f.try_lock().map_err(unavailable)?;
        Ok(f)
    }
    pub(super) fn usage(&self) -> R<Usage> {
        private_root(&self.root)?;
        if self.dedicated && volume_total(&self.root)? > self.cap {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let bytes = tree_bytes(&self.root)?;
        let available = free_space(&self.reserve_root).map_err(unavailable)?;
        let storage_available = free_space(&self.root).map_err(unavailable)?;
        // Count actual assigned-volume use (including filesystem overhead,
        // raw temp files or other allocation), not just apparent DB sizes.
        let used = if self.dedicated {
            bytes.max(volume_total(&self.root)?.saturating_sub(storage_available))
        } else {
            bytes
        };
        let (warning, registration_stopped, receipt_stopped) = pilot_disk_flags(used);
        Ok(Usage {
            bytes,
            used,
            available,
            storage_available,
            warning,
            registration_stopped,
            receipt_stopped,
        })
    }
    pub(super) fn precheck(&self) -> R<Usage> {
        let u = self.usage()?;
        if u.bytes.saturating_add(self.headroom) > self.cap
            || u.available < self.reserve
            || u.storage_available < self.headroom
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(u)
    }
    pub(super) fn privacy_precheck(&self) -> R<()> {
        // Rights verification can run during intake pause or stale backup,
        // but must not endanger the bounded volume or the website reserve.
        let u = self.maintenance_precheck()?;
        if u.storage_available < 4 * 1024 * 1024 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(())
    }
    pub(super) fn intake_postcheck(&self) -> R<()> {
        self.postcheck()?;
        if self.usage()?.used > RECEIPT_STOP {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(())
    }
    pub(super) fn postcheck(&self) -> R<()> {
        let u = self.usage()?;
        if u.bytes > self.cap || u.available < self.reserve {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(())
    }
    pub(super) fn verify_anchor_transport(
        &self,
        bytes: &[u8],
        now: i64,
        fresh: bool,
    ) -> R<(AnchorState, Option<Verified>)> {
        let (anchor, receipt) = verify_anchor_state(bytes, self.public, now, fresh)?;
        if hex::<16>(&anchor.anchor_id) != Some(self.anchor_id) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok((anchor, receipt))
    }
    pub(super) fn verify_transport(&self, bytes: &[u8], now: i64, fresh: bool) -> R<Verified> {
        let (anchor, receipt) = self.verify_anchor_transport(bytes, now, fresh)?;
        if anchor.erasure.as_ref().is_some_and(|f| f.held()) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        receipt.ok_or(StatusCode::SERVICE_UNAVAILABLE)
    }
    pub(super) fn receipt(&self, now: i64) -> R<Verified> {
        self.verify_transport(
            &capped_read(&self.root.join("receipt.json"), MAX_ANCHOR)?,
            now,
            true,
        )
    }
    pub(super) fn historical_receipt(&self, now: i64) -> R<Option<Verified>> {
        let p = self.root.join("receipt.json");
        if !p.exists() {
            return Ok(None);
        }
        self.verify_transport(&capped_read(&p, MAX_ANCHOR)?, now, false)
            .map(Some)
    }
    pub(super) fn maintenance_precheck(&self) -> R<Usage> {
        let u = self.usage()?;
        if u.bytes > self.cap || u.available < self.reserve {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(u)
    }
    pub(super) fn identity(&self, registry: &Connection, stage: &Connection) -> R<StoreIdentity> {
        if stage
            .pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))
            .map_err(unavailable)?
            != STAGE_ID
            || registry
                .pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))
                .map_err(unavailable)?
                != REGISTRY_ID
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let (store, cursor, digest): ([u8; 16], i64, Option<Vec<u8>>) = stage
            .query_row(
                "SELECT store_id,closed_through,last_digest FROM archive_control WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(unavailable)?;
        let rstore: [u8; 16] = registry
            .query_row(
                "SELECT store_id FROM registry_control WHERE id=1",
                [],
                |r| r.get(0),
            )
            .map_err(unavailable)?;
        let sealed: i64 = stage
            .query_row("SELECT day FROM sealed_watermark WHERE id=1", [], |r| {
                r.get(0)
            })
            .map_err(unavailable)?;
        if rstore != store || cursor > sealed || (cursor == -1) != digest.is_none() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok((store, cursor, digest, sealed))
    }
    pub(super) fn continuity(&self, registry: &Connection, stage: &Connection) -> R<(i64, i64)> {
        let st = stage
            .query_row("SELECT seq FROM continuity WHERE id=1", [], |r| {
                r.get::<_, i64>(0)
            })
            .map_err(unavailable)?;
        let rg = registry
            .query_row("SELECT seq FROM registry_control WHERE id=1", [], |r| {
                r.get::<_, i64>(0)
            })
            .map_err(unavailable)?;
        let fault: i64 = stage
            .query_row("SELECT fault FROM retention_fault WHERE id=1", [], |r| {
                r.get(0)
            })
            .map_err(unavailable)?;
        if st < 0 || rg < 0 || fault != 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok((st, rg))
    }
    pub(super) fn admit(
        &self,
        registry: &mut Connection,
        stage: &mut Connection,
        now: i64,
    ) -> R<bool> {
        super::core::erase::require_idle(stage, registry)?;
        let u = self.precheck()?;
        if u.receipt_stopped {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        super::core::pilot_registry_state(registry)?;
        let (floor, _) = super::core::receipt_guard_state(stage)?;
        if now.div_euclid(DAY) < floor {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let verified = self.receipt(now)?;
        let (store, cursor, last, sealed) = self.identity(registry, stage)?;
        if store != verified.store
            || cursor != verified.receipt.archive_cursor
            || sealed < verified.receipt.sealed_through
            || last.as_deref() != verified.last_archive_digest.as_ref().map(|x| x.as_slice())
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let (st, rg) = self.continuity(registry, stage)?;
        let today = now.div_euclid(DAY);
        let maintenance: i64 = stage
            .query_row("SELECT maintenance_day FROM continuity", [], |r| r.get(0))
            .map_err(unavailable)?;
        if st < verified.receipt.stage_seq
            || rg < verified.receipt.registry_seq
            || maintenance < today - 1
            || verified.receipt.sealed_through < today - super::core::GRACE - 3
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let late_archive:bool=stage.query_row("SELECT EXISTS(SELECT 1 FROM closed_periods WHERE kind='week' AND facts>0 AND last_day>?1 AND closed_on<?2)",params![cursor,today-2],|r|r.get(0)).map_err(unavailable)?;
        if late_archive {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let today = now.div_euclid(DAY);
        let expired:bool=stage.query_row("SELECT EXISTS(SELECT 1 FROM staged_events WHERE day<?1) OR EXISTS(SELECT 1 FROM week_pending WHERE day+6-((day+3)%7)<?1)",[today-super::core::GRACE],|r|r.get(0)).map_err(unavailable)?;
        let expired_registry:bool=registry.query_row("SELECT EXISTS(SELECT 1 FROM registrations WHERE coalesce(last_active,first_day)<?1)",[today-90],|r|r.get(0)).map_err(unavailable)?;
        if expired || expired_registry || super::core::has_overdue_candidates(stage, today)? {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        record_receipt(stage, &verified)?;
        // Conservative bounded pager growth and WAL reserve. The host cap
        // includes all files under this private root. No unbounded admissions;
        // the production load test must validate margin under worst payload.
        let grow = GROWTH
            .min(
                self.cap
                    .saturating_sub(u.used)
                    .saturating_sub(self.headroom / 2),
            )
            .min(RECEIPT_STOP.saturating_sub(u.used) / 4);
        for db in [&*registry, &*stage] {
            let pages: i64 = db
                .pragma_query_value(None, "page_count", |r| r.get(0))
                .map_err(unavailable)?;
            let bytes: i64 = db
                .pragma_query_value(None, "page_size", |r| r.get(0))
                .map_err(unavailable)?;
            if pages <= 0 || bytes <= 0 {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let max = pages.saturating_add((grow / bytes as u64) as i64);
            db.pragma_update(None, "max_page_count", max)
                .map_err(unavailable)?;
            db.pragma_update(None, "wal_autocheckpoint", 256)
                .map_err(unavailable)?;
            db.pragma_update(None, "journal_size_limit", 8 * 1024 * 1024i64)
                .map_err(unavailable)?;
            db.pragma_update(None, "cache_size", -4096i64)
                .map_err(unavailable)?;
        }
        Ok(!u.registration_stopped)
    }
}
pub(super) fn check_and_record_receipt(
    tx: &rusqlite::Transaction<'_>,
    verified: &Verified,
) -> R<()> {
    let (serial,digest,started,verified_at,sealed,cursor,stage_seq,registry_seq):(i64,Option<Vec<u8>>,i64,i64,i64,i64,i64,i64)=tx.query_row("SELECT serial,digest,started,verified,sealed,archive_cursor,stage_seq,registry_seq FROM ledger_control WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).map_err(unavailable)?;
    if verified.receipt.snapshot_started_ms < started
        || verified.receipt.verified_ms < verified_at
        || verified.receipt.sealed_through < sealed
        || verified.receipt.archive_cursor < cursor
        || verified.receipt.stage_seq < stage_seq
        || verified.receipt.registry_seq < registry_seq
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let next = verified.receipt.serial;
    if next < serial || next == serial && digest.as_deref() != Some(verified.digest.as_slice()) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if next > serial {
        let previous = verified
            .receipt
            .previous_receipt_sha256
            .as_deref()
            .and_then(hex::<32>);
        if next != serial + 1 || previous.as_ref().map(|x| x.as_slice()) != digest.as_deref() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if tx
            .execute(
                "UPDATE ledger_control SET serial=?1,digest=?2,started=?3,verified=?4,sealed=?5,archive_cursor=?6,stage_seq=?7,registry_seq=?8 WHERE id=1 AND serial=?9",
                params![next,verified.digest.as_slice(),verified.receipt.snapshot_started_ms,verified.receipt.verified_ms,verified.receipt.sealed_through,verified.receipt.archive_cursor,verified.receipt.stage_seq,verified.receipt.registry_seq,serial],
            )
            .map_err(unavailable)?
            != 1
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    Ok(())
}
pub(super) fn record_receipt(stage: &mut Connection, verified: &Verified) -> R<()> {
    let tx = stage
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    check_and_record_receipt(&tx, verified)?;
    tx.commit().map_err(unavailable)
}
fn tree_bytes(root: &Path) -> R<u64> {
    let mut stack = vec![(root.to_path_buf(), 0u8)];
    let mut bytes = 0u64;
    let mut entries = 0u32;
    #[cfg(unix)]
    let device = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(root).map_err(unavailable)?.dev()
    };
    while let Some((dir, depth)) = stack.pop() {
        if depth > 5 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        for e in std::fs::read_dir(dir).map_err(unavailable)? {
            let e = e.map_err(unavailable)?;
            entries = entries.saturating_add(1);
            if entries > 20000 {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let m = std::fs::symlink_metadata(e.path()).map_err(unavailable)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.dev() != device {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
            }
            if m.file_type().is_symlink() {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            if m.is_file() {
                bytes = bytes
                    .checked_add(m.len())
                    .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            } else if m.is_dir() {
                stack.push((e.path(), depth + 1));
            } else {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
        }
    }
    Ok(bytes)
}
#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::KeyPair;
    fn receipt(now: i64) -> Receipt {
        Receipt {
            version: 1,
            store_id: "01".repeat(16),
            serial: 1,
            previous_receipt_sha256: None,
            snapshot_expires_ms: now - 1000 + FRESH_MS,
            protected_temporary_vault: true,
            snapshot_started_ms: now - 1000,
            verified_ms: now - 1,
            stage_sha256: "02".repeat(32),
            registry_sha256: "03".repeat(32),
            stage_bytes: 8192,
            registry_bytes: 4096,
            sealed_through: -1,
            stage_seq: 0,
            registry_seq: 0,
            archive_cursor: -1,
            archive_chain: vec![],
        }
    }
    #[test]
    fn signed_receipt_freshness_lineage_and_contiguous_ranges() {
        let key = signature::Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let public: [u8; 32] = key.public_key().as_ref().try_into().unwrap();
        let sign = |r: Receipt| {
            let payload = serde_json::to_string(&r).unwrap();
            let signature = key
                .sign(&receipt_signing_bytes(&payload))
                .as_ref()
                .iter()
                .map(|x| format!("{x:02x}"))
                .collect::<String>();
            serde_json::to_vec(&Envelope { payload, signature }).unwrap()
        };
        let now = crate::now_ms();
        let good = sign(receipt(now));
        assert!(verify_envelope(&good, public, now).is_ok());
        let mut stale = receipt(now);
        stale.snapshot_started_ms = now - FRESH_MS - 1;
        assert!(verify_envelope(&sign(stale), public, now).is_err());
        let mut changed = serde_json::from_slice::<Envelope>(&good).unwrap();
        changed.payload = changed.payload.replace("\"serial\":1", "\"serial\":2");
        assert!(verify_envelope(&serde_json::to_vec(&changed).unwrap(), public, now).is_err());
        let mut gap = receipt(now);
        gap.sealed_through = 3;
        gap.archive_cursor = 3;
        gap.archive_chain.push(Chunk {
            first: 1,
            through: 3,
            sha256: "04".repeat(32),
            logical_sha256: "05".repeat(32),
        });
        assert!(verify_envelope(&sign(gap), public, now).is_err());
        let mut future = receipt(now);
        future.verified_ms = now + 1;
        assert!(verify_envelope(&sign(future), public, now).is_err());
    }
    #[test]
    fn signed_next_serial_cannot_regress_any_persisted_receipt_field() {
        use ring::signature::KeyPair;
        let key = signature::Ed25519KeyPair::from_seed_unchecked(&[17; 32]).unwrap();
        let public: [u8; 32] = key.public_key().as_ref().try_into().unwrap();
        let sign = |r: Receipt| {
            let payload = serde_json::to_string(&r).unwrap();
            let signature = key
                .sign(&receipt_signing_bytes(&payload))
                .as_ref()
                .iter()
                .map(|x| format!("{x:02x}"))
                .collect::<String>();
            serde_json::to_vec(&Envelope { payload, signature }).unwrap()
        };
        let now = crate::now_ms();
        let mut r = receipt(now);
        r.sealed_through = now.div_euclid(DAY) - 31;
        r.stage_seq = 10;
        r.registry_seq = 20;
        r.archive_cursor = 3;
        r.archive_chain = vec![Chunk {
            first: 0,
            through: 3,
            sha256: "04".repeat(32),
            logical_sha256: "05".repeat(32),
        }];
        let first = verify_envelope(&sign(r.clone()), public, now).unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE ledger_control(id INTEGER PRIMARY KEY,serial INTEGER,digest BLOB,started INTEGER,verified INTEGER,sealed INTEGER,archive_cursor INTEGER,stage_seq INTEGER,registry_seq INTEGER);INSERT INTO ledger_control VALUES(1,0,NULL,-1,-1,-1,-1,0,0);").unwrap();
        record_receipt(&mut db, &first).unwrap();
        let observed:(i64,i64,i64,i64,i64,i64,i64)=db.query_row("SELECT serial,started,verified,sealed,archive_cursor,stage_seq,registry_seq FROM ledger_control",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).unwrap();
        assert_eq!(
            observed,
            (
                1,
                r.snapshot_started_ms,
                r.verified_ms,
                r.sealed_through,
                3,
                10,
                20
            )
        );
        let next = |f: fn(&mut Receipt)| {
            let mut n = r.clone();
            n.serial = 2;
            n.previous_receipt_sha256 =
                Some(first.digest.iter().map(|b| format!("{b:02x}")).collect());
            f(&mut n);
            verify_envelope(&sign(n), public, now).unwrap()
        };
        for change in [
            (|r: &mut Receipt| {
                r.snapshot_started_ms -= 1;
                r.snapshot_expires_ms -= 1;
            }) as fn(&mut Receipt),
            |r| r.verified_ms -= 1,
            |r| r.sealed_through -= 1,
            |r| r.stage_seq -= 1,
            |r| r.registry_seq -= 1,
            |r| {
                r.archive_cursor = -1;
                r.archive_chain.clear();
            },
            |r| r.serial = 3,
        ] {
            assert_eq!(
                record_receipt(&mut db, &next(change)),
                Err(StatusCode::SERVICE_UNAVAILABLE)
            );
            let serial: i64 = db
                .query_row("SELECT serial FROM ledger_control", [], |r| r.get(0))
                .unwrap();
            assert_eq!(serial, 1);
        }
        let good = next(|_| {});
        record_receipt(&mut db, &good).unwrap();
        assert_eq!(
            db.query_row("SELECT serial FROM ledger_control", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
    }
}

#[test]
fn pilot_disk_threshold_flags_are_conservative_and_exact() {
    const M: u64 = 1024 * 1024;
    assert_eq!(pilot_disk_flags(256 * M - 1), (false, false, false));
    assert_eq!(pilot_disk_flags(256 * M), (true, false, false));
    assert_eq!(pilot_disk_flags(316 * M), (true, false, false));
    assert_eq!(pilot_disk_flags(316 * M + 1), (true, true, false));
    assert_eq!(pilot_disk_flags(320 * M), (true, true, false));
    assert_eq!(pilot_disk_flags(384 * M), (true, true, false));
    assert_eq!(pilot_disk_flags(384 * M + 1), (true, true, true));
    assert_eq!(pilot_disk_flags(400 * M), (true, true, true));
}
