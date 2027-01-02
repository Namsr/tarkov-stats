# Proposed pinned native daily writer roles

For the standalone off-season **systemd host**, use the [Night acceptance checklist](../ops/night/README.md#verify-one-scheduled-off-season-run). The container roles below are a separate proposed workflow.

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


## Accepting one authorized Night

This is an evidence checklist, not permission to start, rerun or reschedule
a job. The exact receipt fields below require builds containing
[rank receipts (#924)](https://github.com/Namsr/tarkov-stats/pull/924)
and [collection receipts (#925)](https://github.com/Namsr/tarkov-stats/pull/925).
Fixtures and draft status are not evidence of deployment.

1. Record the approved window, runtime and data-volume identity, expected
   scopes, and previous publication pointers. Require scheduler evidence
   captured from before start through terminal completion. Match the
   parent job to its systemd invocation
   and each expected child job to its own invocation and terminal result.
   A queued job, unit name, wall-clock overlap, or `CYCLE_DONE` alone
   cannot show which execution belonged to this run.
2. Follow the run in order: nickname indexes → profile collection →
   leaderboards → averages/progression. Compare only the matching child
   reports with the same volume's committed data. Apply the per-role
   receipt checks in this runbook; a legitimate unchanged/not-due result
   is not a new publication. Do not silently omit Seasonal or either
   Arena period when expected by the confirmed scope policy.
3. Separately verify ordinary public reads through the deployed Rust
   route on both domains. For each expected leaderboard scope, require
   the correct mode, Seasonal cycle or Arena mode and period, and
   `publicationStatus: ready` with the exact `generation` and
   `generatedAt` from the matched write. Confirm the effective Blast
   Gang ARP scope from the trusted configuration and receipt; the public
   period field alone does not identify it. Require expected content, not
   just HTTP 200; counts can differ from raw storage because of live
   exclusions. Compare promised averages/progression revisions where
   their public contract exposes them; otherwise record that public
   freshness is not independently proven for that surface.

Report **Night not proven** if the invocation chain, terminal evidence,
required scope, committed revision or public read does not match. A fresh
cache, earlier last-good data, a healthy site, or a staged test cannot close
a missing link. Keep observation separate from any change to timer or
writer ownership.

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
