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
  eligible (through day + 14). Temporary day material and weekly carry expire
  after the relevant period + 14 days (weekly carry can last about 20 days).
  Activity credentials expire after 90 inactive days; registration counts are
  **registrations**, not unique lifetime downloads, people, or devices.
- Sealed durable archive files contain projected statistics, not installation
  identifiers, day/week tokens, exact event times or original raid rows.
  Fixed histogram bins, non-overlapping day/week scope, minimum participation
  and dominance checks, whole-category complementary suppression and broader
  weekly pooling reduce disclosure. This is not a mathematical anonymity
  guarantee against colluding/self-registering clients or side information.
  Unmirrored, non-approved exact aggregate candidates have an additional two UTC-day deadline after weekly sealing eligibility (discard at week-end + 17) (not permanent raw history). If authority is unavailable past that deadline, discard candidate rows/markers and hold intake/archive publication for investigation; do not erase verified anonymous archive. Sparse data may be suppressed rather than retained indefinitely in exact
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
APP_V3_ANCHOR_ID=<actual signed owner anchor ID, hex>
APP_ANONYMOUS_V3_ENABLED=0
APP_ANONYMOUS_V3_PILOT_APPROVED=0
APP_V3_PROXY_VERIFIED=0
APP_V3_PRIVACY_CONTACT_ENABLED=0
# Protected operator only; never enabled by an incoming client request.
APP_V3_ERASURE_OPERATOR_ENABLED=0
# Optional lower budgets; absent = provisional absolute ceiling.
APP_V3_REGISTRATIONS_PER_DAY=1000
APP_V3_NEW_RAIDS_PER_DAY=5000
APP_V3_CORRECTIONS_PER_DAY=5000
```

Generate a separate high-entropy proxy credential and provision it exclusively
to the existing native web role and Caddy's protected service environment
(`APP_V3_PROXY_KEY`). Never paste the value into this repository, logs or
shell history. The backend must bind loopback; Caddy overwrites the incoming
proxy-auth and source-address headers, and skips APP access logging. Verify
the actual deployment config and native service logs with synthetic requests
before setting proxy verified. External TLS and upstream/CDN infrastructure
can observe IP metadata; do not claim no party sees it.

The revised 14-day storage format uses a fresh internal schema identity.
Earlier prototype test databases (including pre-erasure schema identities) are not eligible for import or restore; no
production v3 data exists. The wire version remains 3. Invalid daily-budget
settings refuse intake rather than silently relaxing limits; independently
enabled private proof contact remains available.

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
tarkov-backend app-v3-anchor-init <separate-private-anchor> <private-vault> <private-keys>
```

The anchor root must be separate from the vault and key directory, protected on an independent rollback/failure domain (for example owner-approved separate protected system volume/credential storage, not a subfolder in the backup). The CLI creates a one-time signed genesis binding in the empty vault and independent anchor. A missing anchor is refusal, not permission to reinitialize or adopt an old vault. Preserve the independently authenticated highest anchor state, not just a copy inside the vault. Export only `ledger.pub` and the non-secret signed anchor-init ID to the server through the authenticated channel; pin both independently in its protected configuration. The signing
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
   tarkov-backend app-v3-vault-incoming <private-vault> <separate-private-anchor> <manifest-json>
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
   tarkov-backend app-v3-offhost-sign <private-vault>/incoming/<serial> <private-vault> <separate-private-anchor> <private-keys>
   tarkov-backend app-v3-vault-gc <private-vault>
   ```
   Verify the exact immutable receipt serial/digest. Signer requires the protected independent authenticated anchor and atomically updates it before publishing the transport-ready latest.anchored.json signed anchor envelope. If the machine interrupted between immutable receipt and anchor update, retry only the exact identical still-verified bundle; a full older vault or missing anchor is refusal, never automatically adopt it. Signer checks the paired snapshot
   digest/length/SQLite integrity/lineage, contiguous authority, sealed archive
   physical bytes and logical digest. A retry of an already signed receipt
   requires the actual retained pair to still verify. No private signing keys
   or raw database bytes are sent back to VPS.
4. After the signer exits successfully and the independent anchor matches, transfer only the exact transport-ready latest.anchored.json (never a bare immutable receipt) to a protected server control path. The server verifies the signed anchor, pinned ID and embedded receipt on import and every intake request:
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

## Private contact verification (draft; separate release gate)

The published privacy notice must identify the actual operator and a suitable,
owner-confirmed confidential contact (the owner selected the existing official
Email channel on <https://tarkovstats.online/about>; verify it remains suitable
for private requests before enabling intake). Confirm applicable law, lawful
basis, storage locations and notice/response obligations before enabling real
collection. Do not instruct users to post credentials, raw logs or installation
references in public Issues. This code is **not** a public access, correction,
erasure or automatic revocation API. It only verifies control of a currently
retained credential for a specific private support case and allows a private
operator to inspect counts of still-linkable temporary records. No bearer secret,
credential hash, raid content or identifier is returned to the user or printed
in case status. Final projected irreversible aggregate archives are unchanged.

- Separately review and explicitly authorize `APP_V3_PRIVACY_CONTACT_ENABLED=1`
  and actual trusted loopback/proxy/TLS/no-log configuration before activating
  the proof-only endpoint. It stays OFF in preparation/current deployment.
  This endpoint may remain available during an approved later intake pause,
  but it has no registration/activity/raid path and no backup freshness bypass
  for those paths. Storage/proxy/identity safety failures still refuse proof;
  the private contact remains the manual fallback.
- The operator receives a request through the verified confidential channel,
  determines its actual scope (`review`, `correction`, `revoke`, `erase`), and creates a
  new one-time case only under authorized service access:
  `tarkov-backend app-v3-privacy-issue <private-live-root> <purpose> <new-private-file>`.
  The private file contains a 256-bit one-time challenge and purpose, not an
  installation credential. Transfer only the challenge and purpose through the
  confirmed private channel, keep it out of logs/history and handle temporary
  case files under the protected operator lifecycle. The challenge expires in
  24 elapsed hours, maximum 128 pending cases. Explicit APP proof uses only the
  existing DPAPI credential directly over canonical HTTPS, even after sharing is
  turned off; it never creates/registers a key or sends raid/activity data. It
  binds purpose, challenge and authenticated installation atomically; same
  credential's exact repeat recovers a lost reply only within the original
  expiry, other credential/purpose is refused. Strict independent per-minute
  proof limits apply (100 global, 3 per key, 5 per source, 1 KiB request body).
- Private operator `app-v3-privacy-case-status <private-live-root> <case-id>`
  reports confirmed state and counts of still-linkable staged/week-carry and
  receipt-day technical records using existing verified period keys and MACs.
  It never regenerates expired keys. No proof output identifies another
  installation or exposes credentials. Proof cases retain bounded temporary
  mappings until housekeeping (unconfirmed ~2 UTC days maximum, confirmed ~8
  UTC days maximum; validity of challenge remains exactly 24h). A restored
  snapshot conservatively invalidates all older challenges/confirmations, so the
  user must re-verify via private contact; replay cannot reopen a consumed case.
  Existing raw snapshots have their original 48h expiry. A missing/expired key
  or missing data requires a truthful manual lawful response, not re-enrollment,
  a claim of proof, or a reconstructed personal record.
- A private `erase` case is distinct from review, correction and revoke.
  Explicitly confirming it pauses future APP sharing; the private proof route
  returns 204 only for authentication, never an erasure-completed message.
  Only the protected owner operator can start an erasure, after independently
  confirming the request and its scope through the working private contact.
  No public delete or export endpoint exists; local journals and finalized
  irreversible aggregate archive chunks are not changed.

### Verified still-linkable erasure protocol (draft, no live authorization)

Before actual collection, confirm the applicable legal requirements, operator
identity, private contact, request handling, protected backup namespaces and
verified two-host recovery procedure. A confirmed scope alone is not clearance
to start production. Handle each verified request promptly while its facts are
still linkable; no attempt to reconstruct a subject after keys expire.

1. Pause the scheduled owner raw export and transfer job; reconcile the latest
   signed receipt on the VPS and independently anchored owner vault. No
   unresolved archive preparation, unknown raw copies or alternate live store.
   Use only the protected operator context with
   `APP_V3_ERASURE_OPERATOR_ENABLED=1` on both source and owner authority;
   defaults remain OFF. The public APP
   deployment/receipt gates and local affirmative consent are unchanged.
2. Issue an `erase` challenge with `app-v3-privacy-issue`, obtain the
   participant's explicit private proof, then run
   `app-v3-erase-begin <private-live-root> <case-id> <new-private-request-file>`.
   This verifies the actual confirmed case and durably holds intake, private
   proof mutations and archive preparation across both databases. It records
   the count of still-linked facts by original week, the original proof expiry
   UTC day, and a temporary domain-separated commitment to the verified
   subject, not their contents or a durable subject history.
   No target data is deleted before the independently signed hold. If the
   opaque request file was lost during an interrupted start, repeat the same
   case with a new private output path: the existing marker and commitment
   are reused, even if the original proof has since expired; this cannot
   start a fresh operation or authorize redaction.
3. Transfer the opaque request file through the protected operator channel (no
   user tokens or raw personal data). On the independent owner authority run
   `app-v3-erase-hold <vault> <anchor> <keydir> <request> <new-private-permit>`.
   The exact current anchored serial/digest must match. This commits a signed
   restore fence on the independently protected anchor **before any source
   erasure or raw-copy invalidation**. While held, even an old otherwise valid
   signed raw snapshot cannot be restored; permanent aggregate files and
   immutable receipt history are preserved. The command uses the existing
   marker-bound raw cleanup for known old vault snapshots and incoming copies.
   Unknown, conflicting or untrusted paths fail closed and remain subject to
   the previously audited 48-hour lifecycle and explicit operator investigation;
   no broad recursive deletion.
4. Return only the signed hold permit (not the owner signing key), then run
   `app-v3-erase-apply <private-live-root> <signed-hold-permit>`. The exact
   verified operation, independent anchor identity and base receipt must match.
   The original subject commitment is rechecked before source raw-copy cleanup
   and before each mutation; a wrong bound credential fails even if the linked
   fact counts happen to match. Known pre-hold export copies are cleaned using
   their validated markers.
   Only the authenticated installation's still-linked staged/weekly carry facts,
   relevant registration and proof mappings, and current per-key quota slots
   are removed. Affected daily totals and still-open-period evidence are rebuilt
   from remaining authenticated facts, without regenerating expired day keys
   or modifying other contributors or finalized chunks. Existing aggregate
   activity counts and consumed global daily quotas remain unchanged. A
   temporary domain-hashed anti-replay marker rejects re-registration of the
   same erased credential through the erasure UTC day + 14 inclusive, then
   expires; no permanent installation-ID history or auto-key rotation.
5. The hold stays active through either database transaction or power loss.
   Retry the same case/permit when interrupted. Do not clear the fence by hand,
   restore an older raw copy or mark a request completed from proof alone. Normal
   bounded automatic expiry remains independent; if a previously linked
   contribution lost its mapping before redaction, the count mismatch keeps
   intake/archive held rather than claiming success or guessing which aggregate
   to alter. If the confirmed case itself expires, the same conservative hold
   continues. Investigate promptly through the lawful private process.
   The protected owner can issue an explicitly signed terminal indeterminate
   disposition using `app-v3-erase-indeterminate <vault> <anchor> <keydir>
   <case-id> <case_expired|linkage_expired> <new-private-permit>` while the
   independent hold is active, then run `app-v3-erase-apply` with that permit.
   At the original proof deadline, independent retention removes the subject
   commitment, count and weekly evidence from each pending database, leaving
   only the opaque case operation, base receipt and deadline. Admission/restore
   remains held; elapsed time alone cannot authorize redaction or completion.
   A corrupted scope is scrubbed into a non-serving invalid hold rather than
   silently accepted as ordinary expiry.
   `case_expired` is permitted only after the actual original proof deadline,
   not when a still-current proof is missing or malformed:
   it makes no additional erasure, preserves the current source (including any
   still lawfully retained temporary records) and may require a new verified
   request. `linkage_expired` is permitted only when fewer original facts
   remain linkable than at begin because an objectively expired week has valid
   closed-week evidence and no key, each surviving week retains its exact
   original linked count, and the original subject proof is still valid;
   it removes only those still verified facts and does not modify any already
   unlinked final aggregates. Neither is successful erasure. If the original
   permit had already been applied and its response was lost, a newly signed
   indeterminate disposition can conservatively downgrade that exact terminal
   operation without further data mutation or a return to older backups; it
   can never upgrade a failed operation to success. Binding corruption
   or a separate sticky retention/integrity fault requires reviewed recovery,
   not a manual override; the terminal disposition cannot clear such a fault.
6. Only after both DBs have the same terminal disposition and are checkpointed,
   with the temporary subject commitment and original count scrubbed, make an exact
   replacement `app-v3-export`; use the normal protected
   `app-v3-vault-incoming` transfer and `app-v3-offhost-sign`. The external
   signer refuses an ordinary/wrong-operation or mismatched-disposition bundle
   or leftover prior raw
   copies, verifies the clean paired snapshot and exact next receipt/unchanged
   archive chain, then atomically completes the independently signed fence.
   The same exact successor can recover an interrupted anchor update. Existing
   48-hour raw cleanup is the fallback where immediate validated removal is not
   possible; unknown copies can still block completion. Account for all
   designated restore quarantines/transport paths and no generic backups.
7. Import the new anchored receipt using `app-v3-import-receipt`. Only the
   exact completed operation receipt and signed disposition clear the two durable
   hold markers. A
   crash between markers still fails admission until the exact import resumes.
   A later restore uses the clean pair and reapplies ordinary retention and
   conservative daily recovery guards. Never restore an old raw copy, including
   when resolving an indeterminate outcome. Distinguish an actually completed
   erasure from a failed/indeterminate outcome in the private response, and
   confirm success only after the clean pair and exact signed result are
   verified. During the temporary no-raw-recovery window, source local
   journals remain intact; APP receiving may be paused (potentially up to the
   prior raw snapshot's 48-hour expiry, longer if verification/authority is
   unavailable). Eligible unsent data retries from local outboxes, while any
   past the 14-day cutoff remains local.

The synthetic two-host fixture exercises the exact code, including interrupted
anchor/stage/registry steps, old-restore refusal, subject rebinding, ordinary
TTL/proof expiry, signed failed/indeterminate outcomes and clean-pair restoration.
Independent hold covers the supported restore protocol, not arbitrary manual
whole-host/hypervisor rollback outside that protocol. Recovered startup must
require the current independent authority and no untracked raw snapshots.
Actual owner protection, real backup namespace inventory, private channel
agreement, recovery drill, legal review and production owner approval still
gate the release. No individual delete support for already unlinked aggregates,
no physical SSD overwrite promise.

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
  latest signed serial and its original age. 256 MiB warn, new enrollment stops at 320 MiB, all APP intake stops at 400 MiB, 512 MiB hard volume and 5 GiB website reserve. Conservative 4/16 MiB transaction margins may stop enrollment/intake earlier; physical use and apparent file sizes both count. Existing authenticated repeat-registration/activity/raid requests remain eligible between the new-enrollment and receipt stops. Any unverified partial or stale reserve stops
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
  `tarkov-backend app-v3-restore <private-vault> <separate-private-anchor> <new-private-root> <public-hex>`.
  For a two-host restore, first validate locally in isolated protected
  storage, then transfer exactly verified staged files through authenticated
  channels with expiry tracking; do not copy the signing key to VPS.
  Restore is staged in a marked private same-volume quarantine, validated and atomically promoted; configuration refuses a still-marked target. Run `tarkov-backend app-v3-restore-gc <new-private-root>` on the designated restore volume to clean expired interrupted restores and alarm on untrusted metadata.
  A stale snapshot cannot be made fresh by touching files. Recompute expiry
  on restore; never restore public intake until verified. A complete failure
  can lose accepted raw facts after the last backup; backup RPO is bounded by
  actual successful cadence, not zero. Restore preserves known counts but closes new enrollment and new raid/correction receipt mutations through the restore UTC day; exact known replays and existing registrations stay usable. The next UTC day opens a fresh bounded budget. This conservative guard cannot recover unbacked facts and does not fabricate lost activity counts or silently restore the player's local journal. The player's local journal is unchanged.
- For rollback/incident, close both rollout switches first. Do not delete the
  app mount or anonymous archive, change existing site data, enable v2, or
  disable expiration solely because a backup failed. Verify both domains,
  Night/UNTAR and public APP endpoints; launch remains off until exact approvals.

This second-stage production proposal still requires real Linux/Caddy/Windows
installer proof, protected off-host operational setup, measured capacity and
privacy risk assessment on the final metrics. Local synthetic tests are
engineering evidence, not proof of actual VPS/PC deployment or legal anonymity.


## Explicit preactivation sequence (requires the owner's exact approval)

These are conditional operational gates, not actions taken by this branch.
The website code can be deployed with all APP switches OFF only after the
approved merge and standard guarded CI/delivery; the APP installer must not
be published or ordinary user collection enabled until the following actual
synthetic proof passes. If any gate fails, leave intake and publication OFF.

1. Recheck exact deployed SHA, Night/UNTAR idle and both public health
   endpoints. Measure real website disk reserve after other workloads. Prepare
   one dedicated bounded filesystem and mount only its APP subdirectory, not
   the website/player DB. Verify actual non-root web UID/GID, protected
   credentials, sample probe of real free blocks and separate filesystem
   identity. The regular site and Night remain unchanged. Set all rollout/proxy and separate privacy-contact flags OFF during preparation.
2. On the owner Windows PC, use new empty, explicitly chosen private
   directories only. Windows production owner-side CLI requires actual NTFS
   EFS encryption attributes on inheriting directories and every key/raw/anchor
   copy plus an owner/LocalSystem/Administrators-only DACL checked through
   the native security API (other allowed principals/reparse points refuse).
   Verify the current non-admin owner's identity. Set restrictive ACL on the
   new empty parents before enabling EFS: remove inherited broad grants and
   grant only the current owner, SYSTEM and local Administrators. Enable
   EFS with the supported Windows tool only on those empty parents, never
   existing folders, the whole C/D drive, the APP journal or backup history.
   Verify inheritance on a generated test file, and inspect its EFS owner/
   recovery principals using the Windows read-only tool. The owner must
   retain the recovery certificate/key in an explicitly chosen protected
   offline recovery destination, with their own password; no certificate
   secrets sent to the server, GitHub, Library or unapproved cloud storage.
   Do not assume Windows BitLocker or physical separation of C/D: verify
   actual protection/failure-domain suitability, and if unavailable pause.
   Native EFS protects confidentiality at rest, signed hashes protect
   backup integrity; no claim that EFS alone gives cryptographic integrity,
   protects against a fully compromised privileged PC, or physically
   erases storage. The independent anchor is separate from the vault/key
   directories and must be outside an ordinary vault restore/rollback.
3. Before any real data, run the exact Windows owner executable's keygen,
   vault and independent-anchor init in the protected empty parents with
   synthetic source. No plaintext temporary raw landing: incoming command
   validates the anchored prospective serial, creates the marked encrypted
   directory, and reserves empty encrypted stage/activity/archive files.
   Run `tarkov-backend app-v3-owner-protection-check <exact-existing-path>` on every reserved Windows destination before and after transfer (read-only native EFS/ACL check, refuses other OS); signer rechecks the input and verified snapshot files. If
   encryption inheritance cannot be verified or an unauthorized principal
   can read test material, refuse and remove the synthetic raw copy. Do
   not use a system-wide trust store, admin password, or unrelated files
   to complete this test.
4. Provision a separate owner backup SSH key and pinned server host key
   using only the already authorized administrative setup channel. **Do not
   automate with the existing admin/root SSH key.** The new key must be
   restricted (no PTY, agent/port forwarding, arbitrary shell or unrelated
   data access). Use a root-controlled allowlisted command endpoint running
   APP operations as the actual non-root web service owner under the
   existing deploy/Night lock. The exact endpoint and client transfer
   procedure must be reviewed and verified before enabling real intake:
   - Prepare/retry the exact existing marked export serial (never generate
     another after signer acknowledgement is pending); return bounded
     manifest only.
   - Stream only the manifest-listed stage/activity/optional exact archive
     from that private export; no caller-supplied paths, symlink following,
     arbitrary command arguments or generic filesystem read.
   - Owner downloads through the pinned authenticated SSH channel into the
     already-created encrypted reserved files. Use binary streaming with
     manifest size limits (no PowerShell text-redirection of raw bytes,
     plaintext staging folder, or raw data in logs). Verify SHA-256/size
     and invoke exact signer. It verifies all archive receipts, actual
     paired snapshot, immutable history and separate signed anchor before
     publishing the transport-ready latest receipt.
   - Submit only that bounded signed receipt to the private control path;
     server verifies/imports and cleans exactly the acknowledged export.
     A lost ACK retries the same immutable bytes; no skipped serial or
     replacement of an independently anchored receipt. Assert command key
     refuses unknown verbs, paths, unrelated DB reads, oversized input and
     shell/forwarding access before giving it persistent authorization.
5. Install explicit reviewed maintenance/expiry schedules, never from
   a normal web release. Server hourly retention maintenance must run as
   the actual service user, with exact reviewed native binary, dedicated
   mount, root-controlled public role config, nonblocking existing Night/
   deployment lock, low CPU/I/O priority and no restart. Separate
   retention-only entrypoint must still expire raw records even if
   authority/reserve checks fail. On the PC schedule vault GC hourly and
   at owner logon/start, before backup attempt; schedule backup/import
   daily and on recoverable failure, always under the same protected owner
   identity and independent anchor. Avoid storing Windows account passwords
   in scripts/tasks, SYSTEM context cannot substitute the owner's EFS key.
   A powered-off/unavailable PC cannot execute cleanup; intake must pause
   at the 48-hour original receipt deadline. If the owner cannot establish
   reliably available protected storage and cleanup, do not enable. Run
   recovery quarantine GC on the designated restore volume too. Verify
   actual task history and alerts; never extend expiry just to keep intake
   online.
6. Using generated records only, prove both remote hosts, exact TLS proxy
   route and authenticated receiver, actual paired off-host backup, exact
   anchor advancement, lost ACK retry, refusal of stale/full-vault rollback
   and missing anchor, low disk/receipt outage 503, recovery and fresh
   protected restore. Confirm actual fresh/dead storage behavior and no
   raw bytes/bearer/IP in APP logs; test no requests on consent refusal,
   silent update, opt-out and historic raids with exact Windows installer.
   Observe site/Night health and capacity while running a small pilot load.
   Actual independent vault and this drill are mandatory, not replaced by
   host-local copies or a flag saying protection is verified.
7. Only then enable the narrowly approved initial pilot with both explicit
   rollout switches and actual verified proxy config; keep Google/account
   linking, legacy v2 and all public APP reads/rank endpoints absent. Enforce provisional absolute ceilings of 1,000 NEW registrations, 5,000 new logical raid identities, separately 5,000 changed corrections per UTC receipt day, and 200 accepted mutations per credential per receipt day. These are durable atomic controls; repeat acknowledgements do not consume them. No cumulative lifetime installation cap. New enrollment and mutation quotas reopen only on the next UTC day, including after a verified restore. Temporary quota 429 carries Retry-After to the next UTC day; minute limits remain distinct. Storage/authority outage returns 503; client retains eligible unacknowledged contributions and may retry, with no automatic credential rotation or historical backfill. Warn at 256 MiB, stop new enrollment by 320 MiB and all intake by 400 MiB (earlier with conservative bounded-transaction margins), keep physical 512 MiB cap, 64 MiB free guard and 5 GiB website reserve. These ceilings are not a capacity guarantee; configure lower measured values if needed. They do not prove Sybil resistance. No 5,000-installation guarantee: validate full retention, seal, backup and recovery at the intended load before expanding. If any verification fails,
   turn switches OFF and leave the site/Night and user's local journals
   unchanged. A new choice or unreviewed code requires the owner's fresh
   authorization rather than silently extending this plan.
