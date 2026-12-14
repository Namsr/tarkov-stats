# Native origin and writer cutover: proposed contract, not an installer

Prepared against the staged native tree descended from fd726fd. The VPS still
serves #814 under a deploy pin. These proposed files are separate from the
live Caddyfile, Compose project, updater and workflow triggers. A green
preview authorizes neither a release nor installation.

## Serving roles

- Caddy keeps the actual startup/TLS/certificate storage and four hostnames.
  The proposed config preserves Cloudflare peer trust, direct .online denial,
  trusted client IP, HSTS, profile metadata/admission, private paths, and
  normal/AXIS upload limits. It dials only the native site and native
  admission service. An unavailable service fails closed; no Node fallback.
  Compare this to the installed startup config and preserve live TLS/logging
  specifics not represented by the checked-in definition.
- Site and admission use the same immutable tested glibc image, matching
  cohort worker, non-root, read-only rootfs and no host ports. Admission has
  no DB mount. The Compose file requires an explicitly named proxy network
  and named volume: use an isolated network and restored disposable volume
  for rehearsal, not the live resources. Production provider egress is a
  separate parity check.
- Keep role env files private and separate. Caddy requires only the derived
  PROFILE_ADMISSION_PROXY_TAG, never the proxy/signing keys. It replaces
  client-supplied proxy-auth and client-IP headers before calling admission.
  Site settings need compatible AUTH_SECRET, the existing admin subject,
  public Support links/contact addresses, and actual Google/Turnstile parity
  on both zones; never print real rendered env output. Admin SSR requires
  native bans, AXIS match and browser submission handlers, and real packaged
  OCR. The Discord bot remains outside the migration scope, but the
  checked-in Compose points its AXIS_DISCORD_API_BASE_URL at http://web:3000.
  If that key is actually in use, retarget the running bot to the approved
  native origin (or a stable alias served only by Rust) and verify native
  Discord-submit flag, secret/scope and approve/duplicate semantics before
  stopping legacy web. A bot using an external origin must not be changed
  blindly. Preserve session/cookie and www behavior.

## One writer owner, not two scheduler trees

Serving does not imply writer readiness. Some HTTP reads persist cache or
analytics and the app can create state. Don't point new serving or job
containers at the live volume while the legacy writer owner remains active.
No private data or credentials belong on the disposable hosted runner.

1. Inventory installed timers, services, cron, Docker restart policies,
   manual jobs, and continuous AXIS/home/HTTP writers. Record original
   active/enabled/restart state. Identify actual lease/lock files before
   adding any; don't copy every repo timer or assume dormant jobs run.
2. Stage native schedules disabled. Keep the existing common
   /run/tarkovstats-data-sync.lock across index, profile, rank, publication
   and backup lanes; a parent holding it invokes the binary, not a second
   wrapper acquiring the same lock. Preserve separate leaderboard, Seasonal
   and parser-checkpoint lock identities and ordering. Prove a blocked
   contender exits nonzero and persistent ownership survives restart.
3. Match exact current argument/env behavior, deadlines and checkpoints:
   sync-nickname-index (four modes plus active Seasonal); one profile-night
   chain and scheduled catch-up; refresh-leaderboard-standard / seasonal /
   arena with real cutoffs, samples and confirmation; run-native-publications
   for averages, progression and tempo (preserve last good generation).
   Tempo source was absent, so don't manufacture a fake DB in backup;
   rehearse intentional initialization privately before a first enabled
   writer. Home can run sample-home-coverage --once on the current 60-second
   policy after verifying its owner. AWK/shell individual phases must not
   silently call Node. AXIS run-axis-worker carries stream-local leases; do
   not hold the common flock forever around a persistent AXIS worker. Rehearse
   stopping the old continuous container and revoking its restart policy
   before granting native AXIS ownership.
4. Distinguish observed extra work from assumptions: system metrics collector
   is a shell entry point (inspect call chain, not inferred native from its
   Rust API reader), analytics retention has a Python entry point, cache
   maintenance uses df, memory sample uses its own program. Retain these
   existing compatible non-Node operational jobs if downstream paths check
   out. Do not silently drop retention. The old backup shell has a Node
   dependency and its timer is currently disabled; don't revive it blindly.
   A dated Seasonal observations chain is Node; timer enabled/active with
   no next realtime event is not a proven upcoming job. Leave it untouched
   until future trigger/behavior and native equivalent are checked.
5. Rehearse failed step, old/new lock contention, killed child, restart,
   and timeout with controlled fixtures. Have a persistent owner guard for
   timers, Compose restart and direct manual wrapper paths. Do not re-enable
   the old owner automatically after native failure. Old/new writer overlap
   is prohibited; schema-incompatible rollback needs explicit restore.
6. For production, first seek explicit approval for any write quiesce/outage.
   Prepare a watchdog that resumes only originally active units after it
   closes/kills stalled backup readers. Stop scheduling, drain in-flight
   writers, revoke old continuous/HTTP writers, confirm leases/locks, and
   establish the coherent private backup before mounting live data on the
   candidate. The encrypted online SQLite copies at separate times on the
   owner's D: are useful protection, not proof of the same cutover point.
7. Promote candidate serving and inspect real requests through Caddy
   before enabling any new timers. If approved or possible, hold last good
   published results without asserting successful new writes. Do not
   reactivate the old unpinned updater while current main has advanced.

## Route promotion and rollback conditions

Record candidate source SHA, exact tested OCI digest, effective Caddy/Compose
checksums and env key schemas; save old startup file, image IDs and cert
volumes. A ref that discarded its tested image does not give the updater an
equivalent OCI. Only promote the exact bytes independently verified before
promotion; main's ordinary vps-image still uses the hybrid Dockerfile.

The actual startup mount and command must agree after restart. A Caddy API
reload or replacing a file bind-mounted by old inode is not durable alone.
Keep previous Caddy and cert volumes; validate target and then intentionally
recreate/recheck the proxy with permission, without exposing test ports
publicly. This proposal has no deploy command or service activation.

Acceptance includes both zones and www, direct .online origin denial, no
private admission routes, admission outage failure, real AXIS stats (not
just health), no Node/Next proxy, browser assets, auth, representative OCR,
resource limits and restart. Explicit rollback uses pinned known-good image
and matching Caddy file, never per-request fallback; stop new writers and
reconcile SQLite compatibility before restoring prior ownership. Keep an
independently validated native rollback image and encrypted private backup
after stabilizing before deleting any old server code.

## Local validation

Render the Compose file with empty disposable env files, a fixture image
label, and names of an isolated network and volume. Run
scripts/check-rust-site-target.py against local Caddy 2.11.4 and native
runtime using that synthetic Compose JSON. It rewrites only hostname binding,
backend addresses and peer trust for loopback. This is not a live Cloudflare,
provider, Docker/external-volume, systemd or host resource test.

## Hosted proof and a later private transfer

The branch-gated preview test adds an internal-only Compose network, synthetic
admission/provider credentials, the actual native site and admission roles,
and a separate Caddy with the exact packaged v2.11.4 binary. Its production Caddy
source is adapted only for HTTP and synthetic peer IP on that network.
It tests the #810 v3 eight-file restore in scratch with tempo explicitly absent,
and tests 502 with healthy unrelated routes plus a persistent Caddy restart.

After those checks, the hosted job exports the same tested image locally long
enough to log its source revision, image ID, compressed archive SHA-256 and
length. This preview deletes that local archive at exit (no registry or artifact
upload). It therefore does not yet produce transferable release bytes. For
approved promotion, arrange an authorized private recipient/workflow step
first, verify that those exact exported bytes reach the controlled host,
re-inspect the loaded image ID and source label, and run the host gate.
Never substitute a separately rebuilt binary solely because the source SHA
matches and never promote an arbitrary current-main GitHub release.
