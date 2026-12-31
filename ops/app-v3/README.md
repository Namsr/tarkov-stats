# APP v3: permanent aggregates only, OFF by default

This is the aggregate-only successor of the earlier draft, which must not be
rolled out. No ordinary public APP collection, Google, legacy v2, community
read/rank endpoint, or desktop release is enabled by merging this branch.
The already published 0.6.1 remains a local-only journal.

## Data, consent and lifetime

- Before first transfer, require an informed explicit choice. A recommended
  preselected setting is not sufficient. Only new raids after consent are
  eligible. Opt-out stops ordinary network sharing and preserves the local
  journal. No raw OCR, screenshots, player names, account/game credentials,
  or historical journals are uploaded. An affirmative choice is required on
  upgrades from the local-only release too.
- The receiver accepts bounded enumerated/number facts and UTC days with an
  independent per-installation credential, not an account API key. Zero and
  unknown are distinct. Day eligibility includes day + 14; daily IDs expire
  after this window. Compact weekly carry remains until week-end + 14 days
  (at most about 20 days). Exact unmirrored aggregate candidates are discarded
  at week-end + 17 if the external archive is unavailable; a sticky error
  prevents further unsafe intake or incomplete archive publication. No
  indefinite retention of individual raid IDs or exact narrow candidate cells.
  An already inspected, fully digest-bound projection contains no raw
  records; its aggregate-only binding can survive expiry solely so an exact
  independently signed ACK of bytes already delivered can be reconciled.
  Expiry never extends raw retention, authorizes a new export, or clears the
  sticky hold. A later healthy receipt does not silently reopen service;
  use owner-reviewed aggregate-only recovery if the hold persists.
- Temporary raid/weekly staging, registration hashes/credential IDs,
  technical dedup/quota keys, private proof cases and their linking metadata
  remain in active VPS storage. **APP-managed backups never export raw
  stage/registry SQLite, raw digests or personal-case receipts to the owner
  PC.** The website-managed backup excludes the APP temporary mount. Existing
  hosting-provider full VPS disk snapshots may contain temporary server disk
  data, under the provider's separate retention/access policy; their
  configuration is unchanged. Active-service retention and verified erasure
  do not guarantee deletion from independently retained provider snapshots.
  Never restore APP temporary state from an old volume image. No raw copies
  to GitHub/Library.
- Registration credentials expire after 90 inactive days. Exact daily
  activity counters (registrations, active/uploading installations) have no
  individual history and remain nonpublic on the VPS; they are not exported
  in the permanent raid archive and may be lost with VPS temporary state.
  They are not unique humans, devices or lifetime downloads. Public GitHub
  asset download totals are a different data source. Any future safe activity
  projection or public analytics requires separate approval.
- Only reviewed projected permanent raid archive chunks go to the PC.
  Strict schema has no event ID, installation ID/token, raw fields, proof
  cases, or exact event time. Fixed histogram bins, non-overlapping day/week
  partition, minimum participant count, dominance checks, complementary
  suppression and broader weekly pooling reduce disclosure; there is no
  mathematical anonymity guarantee against Sybils or side information.
  Sparse cells may be suppressed. No external public read, named rank or
  exact individual leaderboard. The durable projected archive has no age TTL.
- The owner expressly accepts potential loss of all temporary VPS data and
  of an unrecoverable PC backup/key. An acknowledged upload is not a promise
  of durable inclusion in the finalized archive. If temporary storage is lost,
  restore only the latest independently verified permanent archive and create
  fresh empty local stage/registry DBs. Close all logical raid dates on or
  before the UTC recovery day (HTTP 410 once the session exists), even if
  nominally within 14 days; conservatively block new receipt/enrollment that
  day. The next UTC day is eligible under usual limits. Local journals remain,
  old acknowledged data is not replayed, and activity/proofs/registrations can
  be lost. This prevents a lost source/old replay from duplicating the permanent
  archive; it does not fabricate lost data. Never adopt an older raw snapshot.

## Explicit disabled configuration

Before any code deployment, verify exact independent review and mandatory CI,
owner consent, both domains' health, current web SHA, Night/UNTAR status, site
backup result and existing nonblocking `/run/lock/tarkovstats-deploy.lock`.
Standard guarded web deployment only; no interruption of Night or site data.
Keep all enabled flags OFF, including separate privacy proof and erase operator.
For final explicitly authorized activation, keep the real intake switches
boot-local (a verified runtime-only systemd drop-in in /run, not replacements
in the persistent role environment). First verify that the actual launcher
honors the volatile settings and that reboot defaults OFF. A normal reboot
then pauses APP intake until the operator verifies the current independently
anchored permanent authority and appropriate recovery state and explicitly
re-enables it; clients retain their local journals and retry eligible queued
submissions. The production backup receiver also requires an operator-created
root-owned boot-local verification marker bound to the current boot, pinned
binary and authority and exact live root; it must not automatically recreate
this marker or export or acknowledge new aggregates without it. Independent
local temporary-record expiry remains active. This is a deliberate
availability tradeoff.
Do not claim a runtime-only switch protects a restored VM memory snapshot:
whole-host restore still requires network isolation before APP exposure.
If the actual boot gate cannot be verified, keep intake OFF.

```
APP_V3_STORAGE_ROOT=/app-v3-data
APP_V3_WEBSITE_RESERVE_PATH=/data
APP_V3_LEDGER_PUBLIC_KEY=<actual pinned Ed25519 public key, hex>
APP_V3_ANCHOR_ID=<actual independently protected aggregate anchor ID, hex>
APP_ANONYMOUS_V3_ENABLED=0
APP_ANONYMOUS_V3_PILOT_APPROVED=0
APP_V3_PROXY_VERIFIED=0
APP_V3_PRIVACY_CONTACT_ENABLED=0
APP_V3_ERASURE_OPERATOR_ENABLED=0
APP_V3_REGISTRATIONS_PER_DAY=1000
APP_V3_NEW_RAIDS_PER_DAY=5000
APP_V3_CORRECTIONS_PER_DAY=5000
```

Use a new private dedicated filesystem (64–512 MiB) including stage, registry,
WAL/temp/candidate/archive files. Its fully allocated backing must leave at
least 5 GiB free on the existing site filesystem. Verify separate filesystem
identity, actual mount path and physical free blocks, owner/mode, protected
ancestors. Mount its parent, initialize nonexistent live root as actual
non-root web identity; never place it under generic `/data` backup. The
optional systemd bind template is not applied automatically. Use a separate
fresh synthetic root for all verification and no actual user submissions.

Warn at 256 MiB, stop new enrollment at 320 MiB, all ordinary intake at 400
MiB (earlier at bounded transaction margins), physical cap 512 MiB, 64 MiB free
headroom and independent site reserve. Daily provisional absolute bounds 1000
new registrations, 5000 new accepted raid identities, separate 5000
corrections, 200 changed revisions per token/day. Exact retries are free. No
lifetime installation ceiling, no assertion that 5000 users fit. 429 carries
bounded retry advice; disk/authority/corruption failures are retryable 503.
Actual load and accumulated permanent archive storage must be measured.
No automatic deletion of permanent aggregate files to fit a finite disk.

Configure proxy authentication only in protected service credentials and
Caddy's protected environment, never source, shell history, or logs. Bind the
backend to loopback; Caddy must overwrite source address/auth headers and
exclude APP route access logs; verify actual TLS, missing/spoofed headers and
no sensitive logs before setting proxy verified. External network infrastructure
may observe IP metadata. All public reads and other modes remain OFF.

## Permanent aggregate authority / copy procedure

Use the exact reviewed native binary, new designated protected namespaces and
independently verified owner PC anchor. The owner selected the existing
VPS-to-PC backup pattern; do not modify the existing website backup task or
old disabled APP prototype. An encrypted private archive directory and
separate anchor on owner C/D are suitable where verified. The owner declined
USB recovery media and accepts risk of losing decryptability; do not claim
catastrophic key recovery is proven. The signing key never leaves the owner PC.
No old raw protocol or raw recovery commands are available in this branch.

1. On the owner PC create new empty protected key/vault/anchor roots with
   `app-v3-keygen <keys>`, `app-v3-vault-init <vault> <keys>`,
   `app-v3-anchor-init <anchor> <vault> <keys>`. Native Windows protection
   checks enforce EFS and restrictive ACLs. Verify actual separate anchor
   protected outside normal archive rollback. Only the public key and signed
   anchor identity are pinned on the VPS. A missing or rolled-back anchor is
   refusal, not permission to reinitialize or adopt an old chain.
2. On VPS `app-v3-init <fresh-root>`; install only the public `ledger.pub` and
   pinned configuration. Initial aggregate-only export
   `app-v3-export <root> <root>/export-<unique>` bootstraps the lineage with
   a metadata-only manifest and no raw data. Later `app-v3-maintain <root>`
   prepares eligible projected archive chunks. `app-v3-export` may transfer
   only an exact clean prepared projected `sealed-<first>-<through>.db` and
   the strict version-2 manifest (no source stage/registry hashes, bytes or
   copies). No new export while a prior receipt is pending; retry same bytes.
3. Transfer only the bounded manifest and the optional exact manifest-listed
   projected archive to the owner PC using a pinned separate SSH channel.
   `app-v3-vault-incoming <vault> <anchor> <manifest-json>` reserves only those
   aggregate destinations. Verify protection and exact file inventory. Run
   `app-v3-offhost-sign <incoming> <vault> <anchor> <keys>` with explicit
   protected-vault operator flag. Verify archive schema, actual file/logical
   digest, contiguous non-overlapping chain, independent highest anchor and
   exact manifest. Repeating the exact serial is idempotent and verifies its
   actual immutable aggregate bytes; never generate two versions of a serial.
4. Return only signed aggregate anchor receipt (`latest.anchored.json`), no
   private key or personal case material. `app-v3-import-receipt <root>
   <signed-anchor>` verifies exact manifest/chain and binds the prepared
   projection before local candidate purge. `app-v3-clean-export <root>
   <exact-export-directory>` removes only the already verified transport copy.
   The immutable permanent artifact and receipt history remain. A lost ACK
   retries exact bytes. `app-v3-vault-gc <vault>` only verifies durable
   aggregate authority, never age-deletes verified permanent history.
   An old valid archive receipt remains valid; there is no mandatory ongoing
   raw-snapshot freshness heartbeat. However overdue unmirrored candidates
   and stale local retention close admission until reviewed recovery.
5. For total loss, validate the actual latest complete projected aggregate
   chain against the independent current anchor on the owner PC; restore only
   that permanent archive into a new private root using
   `app-v3-restore <vault> <anchor> <fresh-root> <public-hex>` in the protected
   approved environment. Transfer aggregate files/verified authority only to
   the VPS, no raw DB from either host. This creates fresh empty temporary
   DBs, binds aggregate lineage/cursor, closes all logical raid days through
   recovery UTC day, and never reconstructs prior per-user records. Verify
   fresh restore before any intake. An unverified/suspect host rollback or
   missing current independent authority requires operator review, not use of
   older volume snapshots. For a provider-restored VPS, keep all APP routes
   unreachable and flags OFF before connecting the restored host. Do not
   attach or replay its old temporary APP database. Isolate that old state,
   use only the latest independently verified permanent authority to restore
   a fresh stage, and confirm the current UTC recovery cutoff before any
   reactivation. If safe isolation cannot be guaranteed, do not reconnect
   the restored APP service. If all permanent copies or key are lost, stop
   and ask owner; do not silently start a replacement for the same archive
   history.

The immutable archive copy/receipt can be scheduled with the existing backup
cadence (e.g. every three hours while owner logged in), a separate scoped
restricted command account and host key. No use of root/admin SSH key in an
automatic task. The source forced command must allow only fixed verbs and
manifest-listed file reads, nonblocking shared deploy lock, actual service
identity, bounded signed receipt import; no shell, arbitrary path, forwarding,
raw database access, or secrets in logs. Review and test exact endpoint and
owner task before real use. PC downtime does not cause raw backup creation.

## Private rights requests, VPS only

Owner confirmed official Email via <https://tarkovstats.online/about> as private
contact. Verify suitability and actual operator identity, applicable lawful
basis, hosting and any required notices/rights obligations before activation.
Do not ask users to post tokens, raw logs or installation IDs in public issues.
Separate verified request proof is not erasure or automatic withdrawal. The
client may explicitly stop ordinary sharing and confirm one private case scope
via authenticated HTTPS. No new credential is generated on proof. 204 means
proof authenticated, not deletion completed. Never email/copy the bearer.

Owner-operated VPS-local command with **APP_V3_ERASURE_OPERATOR_ENABLED=1**
in protected operator environment only:

```
app-v3-erase-local <root> <private-case-id> <erase|case_expired|linkage_expired>
```

Only an authenticated, verified `erase` case begins scoped erasure; no public
delete endpoint. Hold intake/archive across both local temporary DBs, bind
verified original subject, linked counts/per-week evidence and actual proof
expiry. Remove only still-linkable subject facts, rebuild affected candidate
and privacy evidence, preserve other contributors/global quotas and prior
immutable archive/receipt history. Remove relevant registration/technical proof
maps; bounded same-key anti-replay marker until erasure day + 14. The local
journal never changes. A previously prepared older projection is preserved
when the verified request concerns strictly disjoint newer linked records;
overlap or unresolved integrity is a refusal. Crash after one transaction
resumes exact operation, no arbitrary reset. An opaque local completion receipt
permits exact response retry only through the original case window. At actual
proof deadline independent maintenance strips
linkable pending metadata and retains only an opaque hold; corrupted scope
stays non-serving. If linkage/proof truly expired, protected operator may give
truthful terminal indeterminate outcome; do not claim successful erasure or
guess a contributor in unlinked aggregates. These are local-only transactions:
no temporary data/case receipt or offhost deletion fence is sent to the PC.
No individual deletion from already irreversibly projected archives. No raw
backups exist to resurrect it. Applicable request handling/availability remain
actual legal and operational gates before real collection.

## Actual activation gates (no automatic release)

- Independently review final exact source and tests; full mandatory CI.
- Verify exact native Linux/VPS normal guarded delivery while Night/UNTAR idle,
  both domains health and backup, isolated capped mount/proxy OFF. Hourly
  local retention-only under service identity and nonblocking deployment lock;
  verify actual expiry even if other checks fail, no website interference.
- On separate synthetic roots, test actual authenticated TLS app upload after
  explicit consent, rejection/no wire when refusing/paused, dedup/corrections,
  expiry, low disk, quotas, local proof vs local erasure and crash recovery;
  no public real-data route. Test only projected archive copy to independent
  owner PC, exact signatures/anchor/lost ACK, proof that no raw stage/IDs
  appear there, stale recovery refusal, fresh restore with old-date 410.
- Verify actual dedicated SSH endpoint and scheduled owner task, archive
  authority, monitoring/error alerts, owner accepted key recovery risk, legal
  operator notice and retention. If any gate fails keep all switches OFF.
- Only separately approved final 0.6.2 publication and initial real intake;
  no Google, v2, public aggregate read/rank or marketing merge by default.
