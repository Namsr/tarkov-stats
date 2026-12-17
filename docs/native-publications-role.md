# Native averages and progression role: staging and review only

The existing publication timer, its installed wrapper, `ops/run-background.sh`,
and `ops/materialize-publications.sh` remain unchanged. The new launcher is
not an installer, does not discover a running web container, and is not
called by any existing unit. Do not schedule it alongside the legacy
publication owner, or point a rehearsal at production storage.

## Launcher inputs and contract

For a private rehearsal, prepare a Docker volume with a verified v3 scratch
restore. Use a runner with the existing background resource slice and
writable disposable lock paths (or run the included mocked host tests).
Supply the named fixture volume plus the exact tested **locally loaded**
image ID (`sha256:<64 hex>`, not a mutable tag) and source revision label
(`40 hex`). Verify the archive/OCI identity before loading it; the launcher
checks the local image ID, matching source label, and native entrypoint, not
provenance or artifact approval.

Inputs are `TARKOVSTATS_NATIVE_JOB_ROLE=averages-progression`,
`TARKOVSTATS_NATIVE_PUBLICATIONS_IMAGE_ID`,
`TARKOVSTATS_NATIVE_PUBLICATIONS_REVISION`,
`TARKOVSTATS_NATIVE_PUBLICATIONS_VOLUME`, and optionally
`TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS` (1–10800, default 10800).
Export only the existing Season settings required for the chosen fixture.
The launcher forwards an allowlist of those settings, not the site's
environment file or provider/signing credentials.

`ops/run-native-publications-role.sh` takes the existing
`/run/tarkovstats-data-sync.lock` (up to 2h) before
`/run/tarkovstats-background-job.lock` (no wait); do not pre-acquire either
lock in a service that invokes this launcher. It verifies the existing
background cgroup bounds, launches one local, isolated, non-root and read-only
container with no network or pulls, and uses the backend and worker from one
immutable image. The data volume is the only persistent writable mount.
The named container does not restart. Signals and deadlines cause cleanup
while the locks are still held. If Docker cannot confirm cleanup, investigate
the fixed role container before restarting any writer; a different owner is
never stopped by the launcher.

The exact command is:

```text
/app/tarkov-backend run-native-publications --without-tempo /data/players.db /data/progression.db /data/average-publications.db /app/tarkov-cohort-worker
```

This opt-in runs averages, the Regular risk backfill and due Regular/PvE
achievement baselines, then progression under one deadline and owner. An
ordinary baseline failure still allows progression but fails the job. A
signal or deadline stops the sequence. The job explicitly reports
`omitted: ["achievementTempo"]`. It neither initializes nor refreshes a
tempo database. A previous successful generation remains readable on failed
or deferred work. The original CLI with a tempo path still performs all
three jobs; production tempo ownership/initialization and any change to the
legacy schedule require a separately staged and approved plan. Exiting
successfully does not prove a generation was rewritten: an otherwise
healthy run can skip a not-due scope. Check current generation and payload.

## Evidence required before ownership changes

The local CLI fixture exercises regular, PvE, Arena and Seasonal average
scopes plus regular, PvE and Seasonal progression. It verifies actual
generation pointers and payloads across a v3 backup and new restore, with
tempo still absent. The host test mocks Docker/systemd and uses real
`flock`, shell signals and deadlines. It does not install a unit, validate
the installed slice on the VPS, perform Docker promotion, or prove that
other installed jobs have relinquished write ownership. Rehearse exact
limits (including SQLite scratch space for legacy achievement sorts and
the cost of rebuilding Regular owners), shutdown/restart and ownership on a
private host before an approved promotion. Keep original timer states and
image digests for rollback.
