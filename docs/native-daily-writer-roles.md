# Proposed pinned native daily writer roles

These are opt-in launchers, not installed services or scheduling changes.
Do not place them behind the old outer flock or let the old and new daily
units own the same lease. Validate the installed unit projection, volume,
runtime identity, provider access, coherent backup and rollback before
granting write authority. The deployment pin is independent.

Install the verified publications entrypoint and its companion
`run-native-pinned-role.sh` as siblings if a separately approved cutover
uses them. Keep the companion basename unchanged. A missing companion fails;
the wrapper does not fall back, infer an image from the running web
container, load/pull images, or allow a Node role.

| Role | Rust command | Network | Additional fence |
| --- | --- | --- | --- |
| `index-regular`, `index-pve`, `index-arena` | `sync-nickname-index MODE` | approved bridge | importer absent |
| `index-seasonal` | `sync-nickname-index seasonal` | approved bridge | Seasonal sync lock + importer absent |
| `profiles-nightly` | `run-native-profile-night` | approved bridge | importer absent |
| `rank-all` | `run-native-ranks` | none | leaderboard lock across every scope |
| `averages-progression` | `run-native-publications --without-tempo` | none | prior staged role contract |

All these production-intended candidates acquire the existing data-sync
lock, role-specific secondary lock when applicable, then background-job
lock. They verify the immutable local image and revision, the active
512/256 MiB cgroup slice and actual pre-existing local volume; they will
not create or switch the data volume. Egress-capable roles additionally
require the exact reviewed local bridge network ID and revalidate it
against the created container. Only the pinned Rust executable runs.
Provider endpoint transport and cutoff values must be tested separately.
`index-seasonal` and `profiles-nightly` pass the operator's existing
`SEASONAL_UPSTREAM_FIXTURE_CONFIRMED` setting by name; they never assign a value.
Absent or false is not confirmation for a `json_feed` Seasonal source. The
regular/PvE/Arena index launchers do not receive this Seasonal-only setting.

## Authority and inputs

The proposed systemd early check is not sufficient. Under the real writer
locks and again before starting the container, the launcher reads only the
small trusted volatile `/run/tarkovstats-native-writes/ready` receipt.
The launcher must run as root. The directory and file must both be
root-owned, with modes 0700 and 0600 respectively. The exact receipt line is the approved
Docker `sha256:<image ID>`, 40-hex source revision, and Docker volume name,
separated by single spaces. A path or matching checksum alone does not grant
permission to mint this receipt. On revocation acquire/fence the true locks,
prevent further starts, and stop known existing holders before switching
authority; removing a file does not stop a container already running.

Configure `TARKOVSTATS_NATIVE_JOB_ROLE` explicitly. Non-publication roles
take `TARKOVSTATS_NATIVE_IMAGE_ID`, `TARKOVSTATS_NATIVE_REVISION`,
`TARKOVSTATS_NATIVE_VOLUME`, and optional bounded
`TARKOVSTATS_NATIVE_JOB_TIMEOUT_SECONDS`. The bridge ID for indices and
profiles is `TARKOVSTATS_NATIVE_COLLECTION_NETWORK_ID`. Existing publication
settings keep their `TARKOVSTATS_NATIVE_PUBLICATIONS_*` names. All roles
also require `TARKOVSTATS_NATIVE_VOLUME_STAMP_SHA256`, the SHA-256 of the
exact approved Docker volume string `Name|Driver|Mountpoint|CreatedAt`
without a newline. Inspect the intended local daemon and keep the raw
mountpoint private; a reused volume name is not authority. Use private
role-specific environment files only after review, never live values in
source, logs or the unit proposal.

For `rank-all`, use the effective (not guessed) legacy cutoff and other
rank parameters: `TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS`,
`TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS`, and the prefixes
`TARKOVSTATS_NATIVE_{REGULAR,PVE,ARENA,SEASONAL}_RANK_MIN_SAMPLE`.
Also specify `TARKOVSTATS_NATIVE_ARENA_LAST_HERO_SAMPLE`,
`TARKOVSTATS_NATIVE_ARENA_ARP_SEASON`,
`TARKOVSTATS_NATIVE_ARENA_ARP_CONFIRMED` as true/false, and
`TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY` as enabled/disabled. Seasonal
must agree with the effective server cycle and applies its existing start
bound. Noncanonical Arena/Seasonal IDs or an enabled but invalid Seasonal
configuration reject the entire batch before any child or write. The single-scope `rank-*` roles are for diagnostics and are not the
production service recipe. The batch validates all policy before writes,
reports scopes independently, and requires positive generation receipts.
A scope failure retains the prior committed generation and returns
aggregate failure even when other scopes published.

The nightly role computes its absolute 07:00 MSK deadline after the locks
and caps it at five hours. Its bounded 160 MiB tmpfs accommodates the
existing 128 MiB feed limit within the unchanged container/cgroup budget;
check actual scratch workload headroom. It uses dedicated `/data/native-parser-refresh.*`
state. Do not copy a live lock or write the previous parser checkpoint
from the new launcher. A checkpoint seed or bounded restart from zero
needs its own scratch proof and a coherent backup decision. Disabled
catchup and independent timers stay disabled; no quiet retirement or
activation is performed here. Verify disk/headroom, provider throughput
and deadlines on an approved scratch volume before any live ownership.

The hosted local-image publications test, mock launcher checks, and
native SQLite fixtures do not prove actual VPS systemd/Docker unit
installation, live egress, live credentials, writer ownership, or a
complete native cutover.

### Identify collection evidence

On the exact approved data volume, compare the emitted nickname-index
receipt's `lastPollAt` with `last_poll_at` for the same mode (and for
Seasonal, the exact cycle). `publishedAt` matches `synced_at` only when
this command committed a new index. HTTP 304 advances only the poll; dry
runs leave both receipt fields null and must not count as a real poll.

For `run-native-profile-night`, look at each of the four entries under
`collectors.modes`, not only the top-level `ok`. Match `summaryAt` to
the saved `last_summary.at` in the corresponding profile-sync metadata
table, selecting the exact Seasonal `cycleId`. `lastAttempted` and
`lastCompleted` describe the last collector attempt, not the sum of all
rounds. Zero can be legitimate; a completed queue task can also reuse an
existing snapshot. Neither outcome is proof of a new profile version.
Where a fresh write is required, verify the expected profile version in
its saved row or snapshot. Parser refresh is separate from collection.

These are writer receipts, not an end-to-end scheduler receipt. Existing
`CYCLE_DONE` markers do not identify their child runs. To attribute the
data to a particular Night, the approved runner must record terminal
parent and corresponding child job/invocation identities and exact
volume/scope. Compare only receipt records from those child invocations
with the saved database state; do not reconstruct attribution from a
recent timestamp, an existing cache entry, or a scheduler exit alone.

The nightly role computes its absolute 07:00 MSK deadline after the locks
and caps it at five hours. Its bounded 160 MiB tmpfs accommodates the
existing 128 MiB feed limit within the unchanged container/cgroup budget;
check actual scratch workload headroom. It uses dedicated `/data/native-parser-refresh.*`
state. Do not copy a live lock or write the previous parser checkpoint
from the new launcher. A checkpoint seed or bounded restart from zero
needs its own scratch proof and a coherent backup decision. Disabled
catchup and independent timers stay disabled; no quiet retirement or
activation is performed here. Verify disk/headroom, provider throughput
and deadlines on an approved scratch volume before any live ownership.

The hosted local-image publications test, mock launcher checks, and
native SQLite fixtures do not prove actual VPS systemd/Docker unit
installation, live egress, live credentials, writer ownership, or a
complete native cutover.
