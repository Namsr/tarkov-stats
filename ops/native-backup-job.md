# Opt-in host backup candidate (no installation)

The wrapper does not replace the current backup unit or its age probe. The
existing approved fence must block new database/HTTP writes, drain all
running/restartable writers, and arm a bounded independent resume watchdog
before invoking this candidate. This is not a fence implementation.

Run with a dedicated trusted account, under an independently supervised
service which kills its whole cgroup on timeout/abort. Use the same lock
directory as all installed writers; the caller must not already hold locks.
The backup root and fence receipt's parent must be canonical, owned by that
account, and mode 0700. Use the true validated data directory (canonical,
not nested around the backup directory), a separate private filesystem with
measured capacity, and an exact locally installed native executable with
protected deployment/ownership. Measure space for the retained prior set as well as the new archive.
Do not mix this wrapper's backup location
with legacy v1/v2 age management. Required tools: Linux GNU coreutils, gzip,
util-linux flock, and a filesystem supporting native v3 no-clobber rename.

Once the operator-controlled fence is established, it may write a mode 0600
receipt containing five newline-terminated lines: expiry as UNIX seconds,
literal tarkovstats-writers-fenced-v1, canonical data-directory path, the
directory's stat %d:%i identity, and SHA-256 of the approved backend
executable. The receipt is deliberately short-lived and must not be reused
between fenced epochs. The watchdog or authorized fence controller must
first stop the backup cgroup and confirm no writers/backup in flight before
resuming the old writers; receipt deletion alone cannot stop an ongoing
archive or prove quiescence. Leave no stale receipt after reboot or release.

    sh ops/backup-db-native.sh --archive BACKEND DATA_DIR BACKUP_ROOT FENCE_RECEIPT SHARED_LOCK_DIR
    sh ops/backup-db-native.sh --check-age BACKUP_ROOT

Exit 75 means contention and no published backup; a real failure is not
success or evidence that today's backup ran. The age probe checks marker and
required archive inventory, not semantic restore. Missing, invalid, expired,
or revoked fence prevents publication. A hidden stage from abrupt SIGKILL or
power loss is not evidence or a complete set; inspect and remove through a
separate recovery procedure only when no backup is running. The wrapper does
not delete any previously published set, including earlier native v3 sets.
An independently authorized, restore-verified retention procedure is separate.

Operator gates remain unchanged: restore exact archives to separate scratch
and verify data witnesses, provision coherent backup of independent state
where needed, authorize actual service configuration and deadline, keep the
working site on its current deployment until verified cutover. No automatic
Node fallback.

Synthetic proof: python3 tests/native-backup-job.test.py ABS_NATIVE_BINARY

### Optional admin analytics metadata gate (staging only)

On POSIX, with Python 3 and its SQLite module, run this only on an independent,
checkpointed restore in a private directory, with no other connection or writer:

    python3 scripts/check-analytics-restore.py /absolute/path/to/staged/admin-analytics.db

Do not pass the live data directory. The check rejects symlinks, hard links,
sidecars, and WAL-format database files before SQLite opens them. It opens with
SQLite `mode=ro` and `query_only` and does not convert formats or run upgrades.
It verifies the known audience table and trigger definitions (including the
legacy auth table rename), and both audience schema-marker values. It returns
nonzero for unknown definitions or incomplete upgrades, even if a different
DDL spelling might be equivalent. It reads no analytics records, prints no
paths or values, and does not replace checks for restorable data, writer
ownership, analytics retention, or the actual native service. A failed gate is
not permission to repair or convert the database in place.

Synthetic proof, with Node 22 for the existing legacy fixture owner:
`NODE=node python3 tests/analytics-restore-preflight.test.py`.
