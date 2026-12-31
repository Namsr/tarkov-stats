# APP storage and recovery

These files are inactive templates. No site backup, deployment timer or public
endpoint installs them. Keep APP_TELEMETRY_ENABLED and APP_TELEMETRY_DB unset until the pilot is approved.
Use one native web process. Desktop authentication remains independent.

## Provisioning for a future Linux rehearsal

Use synthetic data first. Require Python 3.11+ with sqlite3, gzip and zlib.
Prepare three separate mounts. Keep the underlying mount points empty and
root-owned. Create the child directories only on mounted filesystems, owned by
tarkov-web, mode 0700, without symlinks. Use umask 077 for manual operations.

| Directory | Purpose | Initial budget |
| --- | --- | --- |
| /srv/tarkov-app/live | Local SQLite, WAL, SHM and private runtime counters | Expandable 30 GiB |
| /srv/tarkov-app-work/stage | Local scratch for snapshot and SQLite sorts | 30–40 GiB, revisit as the database grows |
| /srv/tarkov-app-vault/archive | Independent off-host storage | Size for retained sets plus the next full snapshot and reserve |

At 5,000 installations and ten raids each per day the synthetic mixed workload
projects about 9.1 GiB/year. Allow 12 GiB/year before WAL and backups. Track
actual weekly growth. At less than 5 GiB plus 32 MiB free, ingestion can return
503 so pending uploads stay queued. Expand storage before reaching the limit.
Keep accepted history indefinitely, including after sharing stops, unless
the installation explicitly withdraws its contribution.

Require authenticated encrypted transport, encryption at rest and independent
immutable versions outside the web account's control. The vault must support
POSIX ownership, rename and fsync. Verify the destination identity externally.
Gzip and SHA-256 provide compression and corruption checks only. The version-2 archive manifest binds a persistent random store identity, both
SHA-256 digests, counts and snapshot start/verification time. Verify store lineage
on receipt and recovery. The archive includes installation verification hashes. Restrict access like the live DB.
Agree an external rotation policy before launch, for example seven daily, four
weekly and three monthly versions. Budget conservatively for 15 full sets at
12 GiB each plus filesystem overhead in year one. The tool never prunes sets.

1. Check all three mounts, free space and ownership. Install storage.py as
   root-owned /usr/local/lib/tarkov-app/storage.py and app-storage.env.example
   as /etc/tarkovstats-host/app-storage.env. Keep the web reserve and probe in sync.
2. Only for a brand new store, run the matching backend as tarkov-web on the host
   with the command below. If the file unexpectedly disappears, recover it.
   The normal server refuses to create a replacement. Preserve any sidecars.
3. Rehearse the backup, restore and offline probe below. Repeat with live writes
   in staging. Measure probe latency, WAL growth and restore duration at scale.
4. Validate the service and timer pairs with systemd-analyze verify in staging.
   Test missing mounts, read-only media, alert delivery and restart. The backup
   service asserts all three mounts and the health probe reports missing paths.
5. For a separately approved pilot only, the proposed web drop-in goes in
   /etc/systemd/system/tarkovstats-host-web.service.d/90-app-storage.conf,
   after 82-native-web-release.conf. The bind alone leaves APP routes disabled. The launcher reads its web keys from public-web.json, ignoring inherited service environment variables.
   APP_TELEMETRY_ENABLED=1 is a separate explicit gate. Leave it unset for
   deployment and all pre-pilot work.
   Verify the effective BindPaths contains the original players bind followed
   by the optional APP bind, in the exact format checked by host-deploy/install.sh.
   Verify host and sandbox see the same DB inode, and no vault or scratch bind.
   If a check fails, leave ingestion off. No other unit needs the web drop-in.

```sh
tarkov-backend init-app-telemetry-db /srv/tarkov-app/live/raids.db
```

## Backup and recovery drill

Run as the directory owner with a fresh private recovery directory on a separate
local filesystem. Set SET_NAME to the exact published set from backup output.

```sh
set -eu
umask 077
tool=/usr/local/lib/tarkov-app/storage.py
db=/srv/tarkov-app/live/raids.db
vault=/srv/tarkov-app-vault/archive
export SQLITE_TMPDIR=/srv/tarkov-app-work/stage
python3 -I -B "$tool" backup --db "$db" --work "$SQLITE_TMPDIR" --vault "$vault"
python3 -I -B "$tool" check --offline --db "$db" --work "$SQLITE_TMPDIR" --vault "$vault"
target=/srv/tarkov-app-recovery/drill/raids.db
python3 -I -B "$tool" restore --drill --set "$vault/${SET_NAME:?select verified set}" --target "$target"
```

The proposed schedule is 06:40 UTC daily with hourly retries up to three
starts per 24 hours. Check for overlap with Night before enabling. SQLite online
backup captures committed WAL changes. The private staged snapshot is rebuilt with SQLite VACUUM before publication,
which requires scratch space for the staged DB and up to two additional DB sizes.
This prevents publishing previously freed pages in new archives; no live VACUUM
or physical erasure of old archives, WAL files or storage media is promised.
Publication follows a read-back, decompression, both SHA-256 checks, schema, quick_check, foreign keys, individual
facts and aggregate comparisons. Update the verifier alongside archive schema
changes. Ignore hidden partial sets. Investigate failed jobs immediately.
Repeat a separate recovery drill monthly from an immutable version.

On incident, stop APP traffic and writes, preserve the original database and
sidecars, select the most recent trusted set and restore only to a new path.
Compare counts and sampled summaries. Explicit withdrawal deletes all of that
installation's live facts and rollups, retaining only an authenticated
credential tombstone to prevent re-registration. An explicit `--drill` restore is ONLY a copy verification drill: its
archive hash and facts are verified before the resulting database is marked
with a deliberately non-serving application ID. A restore without either
`--drill` or `--withdrawals-from` is rejected. For actual recovery, obtain a private verified
quiescent database that covers every confirmed withdrawal and block up to the
service shutdown, and use:

```sh
python3 -I -B "$tool" restore --set "$vault/${SET_NAME:?}" --target "$target" \
  --withdrawals-from /private/verified/latest-authoritative.db
```

This applies both withdrawal tombstones and credential blocks while the restored
file is still temporary, then verifies every fact and aggregate. Verify the
source's provenance/completeness (matching store identity is required but cannot
prove coverage of more recent withdrawals); never substitute an older snapshot for
missing withdrawal coverage. If unable to account for every confirmed deletion,
keep ingestion disabled and do not serve recovered statistics. Before any
real pilot, establish independent retention of withdrawal receipts/coverage
and access controls for old backups; test total-disk-loss recovery as well as
ordinary copy restore. Do not claim physical erasure from retained old archives.
Switch paths only after validation. A daily snapshot can lose roughly one day
of confirmed uploads, longer after missed jobs. If that loss is unacceptable,
require a shorter recovery point before launch.

## Monitoring

The proposed probe runs every 30 seconds. The web process publishes private
one-minute windows of status counts including 429, slow requests, peak occupied
slots and elapsed milliseconds. No identifiers or request bodies are exported.
Offline mode skips the heartbeat only for rehearsal. The probe checks newest
manifest metadata and archive size. Full verification runs at backup and restore.

Investigate nonzero probe exits in the service journal. Watch for headroom below
2 GiB over reserve, WAL at least 1 GiB, insufficient scratch or vault capacity,
backup older than 30 hours, stale runtime over 180 seconds, any 5xx, at least
20 client errors, requests taking at least one second or peak occupancy of 28.
Check disk and queue pressure before retrying failed jobs.

Feed /run/tarkov-app-health/app-storage.prom to an authorized private collector
as root or the service owner. Use alerts.yml.example with a dedicated target,
check missing samples and test delivery to the operator. Monitor failed systemd
jobs independently. No collector, notification channel, remote credentials
or timers are configured by this repository.

## Local verification

Run python -I -B ops/app-storage/test_storage.py and cargo test --locked --offline
app_ in rust/backend for the Rust subset. The Windows rehearsal with 5,000
synthetic installations recovered 150,000 raids and 150,000 daily facts. Snapshot
81,514,496 bytes, gzip 52,366,980 bytes, restored SHA-256 matched the manifest.
This exercise used local directories and did not measure remote throughput.

## Bounded shared-disk pilot

Only on the shared-disk pilot set APP_TELEMETRY_SHARED_DISK=1 in both
the probe environment file and the launcher's public web configuration.
Use private live, stage and pending siblings below /srv/tarkov-app instead
of the three dedicated mounts. Use the pilot backup service with pilot.py. Apply the dedicated
`90-shared-pilot-health.conf.example` health service override only for this
pilot, so the probe reads those same paths. Use the same reserve in web and
probe/backup environment; 5 GiB is the enforced minimum. Before activation,
replace and rehearse the PC receiver with the current version-2 storage format
and use `restore(..., drill=True)` for its verification; legacy synthetic
version-1 receipts cannot authorize ingestion.
Keep one pending snapshot until the receiving PC has checked both SHA-256
values, restored the data to a new temporary database and verified aggregates.
Acknowledge its exact manifest digest only after the verified copy is durable.
Only the matching transit copy is removed. Retain all live history.

Complete an initial off-host restore before enabling ingestion. Web writes
return temporary failure with missing, malformed or oversized PC receipt,
after 48 hours from the verified snapshot start (receipt file mtime is not
authoritative), at a WAL of 128 MiB, or below the site reserve. SQLite
caps the main database at 512 MiB per connection. This excludes WAL and
temporary files. Investigate at 400 MiB or a 64 MiB WAL. Expand in advance.
The initial PC path is a recovery copy, not an immutable off-site vault.
