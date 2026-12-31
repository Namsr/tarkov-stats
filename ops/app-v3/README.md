# APP anonymous v3: proposed pilot, off by default

This is a release gate, not permission to deploy, enable collection, install
anything on a player's PC, or publish a client. It supersedes the frozen v2
proposal for APP data. Existing release 0.6.1 remains a local-only journal.

## What is and is not collected

- An explicit choice before first transfer is required. The recommended setting
  may be preselected, but a preselected option alone is not consent. The
  client sends only newly collected raids after consent, never historical
  journals, screenshots, OCR text, game or Windows credentials, or nicknames.
  Opting out stops future requests (including activity requests) and does not
  remove the local journal.
- Allowed v3 JSON is time-coarsened UTC-day facts and bounded numeric/enumerated
  fields. Zero is distinct from unknown. Credentials are scoped per APP
  installation, never an account or web API master key. They are separate
  from any Google or profile flow.
- Corrections and duplicate receipts are handled while the UTC day remains
  eligible (through day + 30). Temporary day material and weekly carry expire
  after the relevant period + 30 days (weekly carry can last about 36 days).
  Activity credentials expire after 90 inactive days; registration counts are
  **registrations**, not unique lifetime downloads, people, or devices.
- Sealed durable archive files contain projected statistics, not installation
  identifiers, day/week tokens, exact event times or original raid rows.
  Fixed histogram bins, non-overlapping day/week scope, minimum participation
  and dominance checks, whole-category complementary suppression and broader
  weekly pooling reduce disclosure. This is not a mathematical anonymity
  guarantee against colluding/self-registering clients or side information.
  Unmirrored, non-approved exact aggregate candidates have an additional two UTC-day deadline after weekly sealing eligibility (not permanent raw history). If authority is unavailable past that deadline, discard candidate rows/markers and hold intake/archive publication for investigation; do not erase verified anonymous archive. Sparse data may be suppressed rather than retained indefinitely in exact
  small cells. Ranking/public read, month/season rank bins and external release
  of archive slices are separate decisions. No claim of individual or named
  global rankings, exact downloads or error-free client-reported stats.
- Long-lived *sufficiently anonymized* statistics have no age TTL. Temporary
  snapshots, transport copies and interrupted copies have their own bounded
  48-hour lifecycle from snapshot start. Loss/corruption of expiry metadata means the known temporary raw copy is untrusted and must be discarded; unknown paths are not touched. This is not a guarantee of physical
  SSD overwrite or a promise to retain pseudonymous records forever.
  Requirements for lawful temporary processing and handling requests must be
  checked before actual collection. Do not retain or export raw backups in a
  generic website backup/OneDrive/Recycle Bin.

## Before any production change

1. Confirm exact website and APP candidate revisions, independently reviewed
   with the full release checklist and all mandatory CI green. Confirm actual
   exact signed-off authorization. No automatic release from a merge. The old
   v2 API and Google/desktop login stay disabled; all public APP read/rank
   endpoints stay absent.
2. Run the synthetic API, capacity and archive/restore tests on Linux and
   Windows. Verify actual TLS routing, spoofed/missing proxy credentials,
   malformed input, replay/lost acknowledgement, revisions, expired/stale
   receipt, low space, and no secret/body/IP APP logs. Verify app fresh/upgrade
   informed consent and offline behavior with exact installer, not only a
   test harness. Check all remaining release gates independently.
3. On the existing host, read-only inspect Night/UNTAR status, actual unit
   configuration, running web SHA and website health first. Only use the
   existing safe web delivery and deployment lock
   `/run/lock/tarkovstats-deploy.lock`. Do not interrupt Night, restart the
   scanner or change the player database. Defer if the lock is held.
4. Provision a separate bounded filesystem (64–512 MiB usable, pilot upper
   bound 512 MiB), including DB/WAL/temp/export/archive files. Its backing
   allocation must leave at least 5 GiB available to the existing website
   filesystem. Verify separate filesystem identity, owner/mode, protected
   ancestors, disk reserve and real peak temporary usage after provisioning.
   Keep the app root private (0700 on Unix; actual owner-only ACL on Windows);
   mount the dedicated volume **parent**, then initialize its previously
   nonexistent live subdirectory as the actual non-root web runtime user.
   Do not substitute /data, the players database, or an arbitrary shared
   directory. The dedicated bind is only the optional
   `90-app-v3-storage.conf` template. Do not apply it automatically.
5. The owner-controlled, independent PC vault must be encrypted at rest,
   owner-only, outside public/cloud-synchronized backups and independently
   reachable. Keep the signer private key off the VPS. Confirm authenticated
   SSH host key and owner-only transport, no token/secret output. Use a
   separate protected monotonic authority/anchor for the highest signed
   receipt serial/digest; immutable contiguous filenames detect pointer
   rollback, not compromise/rollback of the *entire* authority. Do not
   approve restore based on a server-local receipt or latest pointer alone.

## Disabled configuration (proposal only)

In protected web role configuration, use the actual native launcher/credential
mechanism and the audited mount paths:

```
APP_V3_STORAGE_ROOT=/app-v3-data
APP_V3_WEBSITE_RESERVE_PATH=/data
APP_V3_LEDGER_PUBLIC_KEY=<actual pinned Ed25519 public key, hex>
APP_ANONYMOUS_V3_ENABLED=0
APP_ANONYMOUS_V3_PILOT_APPROVED=0
APP_V3_PROXY_VERIFIED=0
```

Generate a separate high-entropy proxy credential and provision it exclusively
to the existing native web role and Caddy's protected service environment
(`APP_V3_PROXY_KEY`). Never paste the value into this repository, logs or
shell history. The backend must bind loopback; Caddy overwrites the incoming
proxy-auth and source-address headers, and skips APP access logging. Verify
the actual deployment config and native service logs with synthetic requests
before setting proxy verified. External TLS and upstream/CDN infrastructure
can observe IP metadata; do not claim no party sees it.

No remote database/UI path enables public collection by itself. A current
signed PC backup receipt, monotonic live continuity, retention and maintenance
checks, writer/quota/disk locks, and explicit rollout flags are required on
each intake request. Missing/stale receipt or failing checks return temporary
unavailable; retain unconfirmed eligible revisions locally. If the owner PC
is off beyond receipt freshness, intake must stop, not bypass the guard.

## Operator commands, stage only until explicitly approved

All examples are command shapes, not a script to run against production.
Use the exact reviewed `tarkov-backend` binary for each host and an independent
temporary synthetic root before any actual collection. Do not put secret
values into arguments or logs. A nonzero exit is refusal; investigate, do
not disable the guard.

**Owner PC (protected private directories which do not yet exist):**

```
tarkov-backend app-v3-keygen <private-keys>
tarkov-backend app-v3-vault-init <private-vault> <private-keys>
```

Export only `ledger.pub` to the server through the authenticated channel,
pin the same key independently in its protected configuration. The signing
PKCS8 private key never leaves the owner vault.

**Server (actual web runtime ownership, Night-safe lock):**

```
tarkov-backend app-v3-init <new-private-live-root>
tarkov-backend app-v3-retention-only <private-live-root>
tarkov-backend app-v3-maintain <private-live-root>
tarkov-backend app-v3-export <private-live-root> <private-live-root>/export-<unique>
tarkov-backend app-v3-status <private-live-root>
```

Install only the verified public key as
`<private-live-root>/ledger.pub` after init and before the first maintain/export.
The operator export includes a marker written before raw bytes, exact clean
stage and activity DBs, manifest, and an optional already-inspected archive
chunk. Destination must be a fresh direct child of the private root. Preserve
this exact bundle until its receipt is imported, or expiry. Do not make a
second same-serial export when a receipt has been signed but import is pending.

**Owner PC (actual encrypted vault, authenticated transfer):**

1. Transfer only the small manifest into a protected temporary control path.
   Run:
   ```
   tarkov-backend app-v3-vault-incoming <private-vault> <manifest-json>
   ```
   This validates prospective authority lineage and creates
   `<private-vault>/incoming/<serial>` with expiry marker before receiving files.
2. Transfer only the manifest-listed data files (stage.db, activity.db,
   optional exact sealed range) to this marked directory. Use restrictive
   file permissions, no symlinks, no browser/Library/GitHub. Never overwrite
   an existing verified file with different bytes. For a transfer interrupted
   before completion, validate against the exact manifest; if needed resume
   the same known file in that same private marked directory. Do not create
   untracked persistent raw copies.
3. After independently verifying actual protection and identity, set
   `APP_V3_VAULT_PROTECTED=1` for the signer environment only and run
   ```
   tarkov-backend app-v3-offhost-sign <private-vault>/incoming/<serial> <private-vault> <private-keys>
   tarkov-backend app-v3-vault-gc <private-vault>
   ```
   Verify the exact immutable receipt serial/digest and update the
   independent protected monotonic anchor. Signer checks the paired snapshot
   digest/length/SQLite integrity/lineage, contiguous authority, sealed archive
   physical bytes and logical digest. A retry of an already signed receipt
   requires the actual retained pair to still verify. No private signing keys
   or raw database bytes are sent back to VPS.
4. Transfer only the exact signed receipt to a protected server control path:
   ```
   tarkov-backend app-v3-import-receipt <private-live-root> <signed-json>
   tarkov-backend app-v3-clean-export <private-live-root> <exact-export-directory>
   ```
   Import verifies lineage, monotonic continuity and exact pending archive
   before permitting local purge and acknowledges the same signed serial.
   If a transfer/import ACK is lost, retry the same bytes; do not skip a serial.
   Source transport copies are removed after acknowledgement or 48h expiry.
   Loss of valid expiry metadata is treated as untrusted temporary material: known raw copies are removed, unknown files retained for operator investigation, and authority stays failed closed.
   Vault temporary copies expire from the original start, not last touch; the
   permanent identifier-free archive and signed receipts do not expire.

## Ongoing maintenance, restore and stop conditions

- Before enabling, verify an explicitly scheduled, protected hourly local
  maintenance/expiry job and off-host PC expiry job independently. Use the
  actual service user and approved pinned executable; nonblocking existing
  deploy lock, low CPU/I/O priority, no Night overlap. Verify behavior through
  PC/VPS restart, expiry and stopped-PC interval. Powered-off or inaccessible storage cannot execute an expiry job; this is a production gate requiring reliable owner-controlled protected availability and a verified cleanup-on-start, not a promise that an offline PC physically erased files. Do not activate timers from
  this change. A daily signed backup is a suggested cadence; 48h maximum
  freshness is a hard intake gate, not permission to extend raw retention.
- Check stage/registry and WAL sizes, temporary transport and archive growth,
  physical free blocks, website reserve, oldest temporary data, backlog,
  latest signed serial and its original age. 400 MiB warn, 512 MiB hard volume
  and 5 GiB website reserve. Any unverified partial or stale reserve stops
  admission. No real data until a loss/recovery drill and alert delivery work.
  Permanent archive growth can eventually require more storage; pause and
  review capacity, never silently delete durable anonymous history.
- Retention-only maintenance is independent of receipt, website reserve and the other database: it attempts expired identifier removal even if one source or database is corrupted. If an expired period cannot be materialized safely, expired temporary facts/keys are discarded, a persistent fault blocks intake/archive publication, and an operator must investigate before any restart. No unknown path or existing durable anonymous archive is deleted. This privacy-first failure can lose that invalid candidate contribution.
- If an old permanent aggregate chunk is missing or corrupt, signer/restore
  fail closed; expiry still removes expired known temporary raw copies.
  Unknown files/symlinks produce refusal and require private operator
  investigation without widening cleanup. No general recursive deletion.
- Restore only the latest independently authenticated complete authority,
  never a standalone older DB. Verify it against the protected external
  highest serial/digest anchor. Use a fresh private root on the actual
  dedicated filesystem with receipt and public key pinned to that lineage:
  `tarkov-backend app-v3-restore <private-vault> <new-private-root> <public-hex>`.
  For a two-host restore, first validate locally in isolated protected
  storage, then transfer exactly verified staged files through authenticated
  channels with expiry tracking; do not copy the signing key to VPS.
  Restore is staged in a marked private same-volume quarantine, validated and atomically promoted; configuration refuses a still-marked target. Run `tarkov-backend app-v3-restore-gc <new-private-root>` on the designated restore volume to clean expired interrupted restores and alarm on untrusted metadata.
  A stale snapshot cannot be made fresh by touching files. Recompute expiry
  on restore; never restore public intake until verified. A complete failure
  can lose accepted raw facts after the last backup; backup RPO is bounded by
  actual successful cadence, not zero. The player's local journal is unchanged.
- For rollback/incident, close both rollout switches first. Do not delete the
  app mount or anonymous archive, change existing site data, enable v2, or
  disable expiration solely because a backup failed. Verify both domains,
  Night/UNTAR and public APP endpoints; launch remains off until exact approvals.

This second-stage production proposal still requires real Linux/Caddy/Windows
installer proof, protected off-host operational setup, measured capacity and
privacy risk assessment on the final metrics. Local synthetic tests are
engineering evidence, not proof of actual VPS/PC deployment or legal anonymity.

