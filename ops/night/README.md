# Native Night: source and verification

The installed Night and the native website have separate release lifecycles. Source for the
off-season Linux operator and its Rust CLI is maintained here on `main`. The app's normal
CI and site delivery do not install Night, change systemd units, or run the collector.

## UNTAR Control

The optional `tarkovstats-host-untar.timer` runs `night.py --untar` every 15 minutes
outside 00:00–00:59 UTC. The existing `--offseason` invocation stays independent.
Both use the same three locks. A busy host defers the UNTAR job to the next tick.
The standalone archive includes the collection, timer and promotion units. Installing the tested Night
release and enabling the separate timer are explicit host operations.

The probe requires the confirmed UNTAR catalog `6ae4930d8814ccf1cd045e5b`, a complete
updated feed with a version in the past day and a matching decodable profile.
The catalog starts on October 5. The collector keeps that metadata separate from
the December 26 midnight Moscow cutoff for feed entries, profile versions and
activity. The index must have a Last-Modified date in the new season. A missing date,
conflicting cycle, reused catalog ID or changed boundaries require investigation.
The UNTAR job uses the same verified HTTP byte ranges as Night for the live feed,
nickname index and public profiles. The probe reports which stage is still waiting.
The operator reads the existing seasonal minimum sample from the rank credential.
It preserves previous cycles, adds translated perk definitions by ID, and
publishes a season ranking only after the queue drains with a current profile
and a matching modifier catalog. A waiting, deferred or pending event does
not certify publication. Once the ranking commits, the collector refreshes only
the active season's population and progression (including achievement percentages)
at most hourly after success, and its bilingual achievement reference every six hours.
Reference metadata is separate from percentages computed from the profile sample.
An unavailable reference does not undo ranking or block the other stages. Look for
`retained` versus `published` with the serving SQLite receipt, or `partial` with the
failed stage names. A failed stage is retried on the next eligible tick; fresh
successful stages are retained. The archive is not a fallback publication target.

After a successful collector exit, the promotion service checks committed state
under the deployment lock. The unprivileged reader requires a completed queue,
matching season and catalog bounds, and a publication at least as recent as the
collector summary. First place must link to a saved profile and snapshot.
The deployment includes `promote_untar.py` under `/usr/local/lib/tarkovstats-untar-switch`.
The root-owned state directory `/var/lib/tarkovstats-untar-switch` contains only
the end timestamp and confirmation receipts. The Linux HTTP entrypoint uses
the active marker only when configured for Kord Breach. It keeps all other
settings and leaves credentials and background jobs unchanged.

One web restart activates UNTAR. Confirmation requires both the new default
ranking with the expected generation and the archived Kord Breach ranking.
Failure restores the previous default. Future successful runs skip a confirmed
switch. Population publications remain separate.

## Off-season verification

Run `python3 -B -m unittest discover -s ops/night -p 'test_night.py'` and the backend's
locked release unit tests before promotion. The **Native night Linux** PR check runs both
without production databases or credentials. A manual dispatch on `main` can also create
a standalone artifact containing the exact source revision, two executables, `night.py`,
and their SHA-256 manifest. It never uploads anything to the VPS. A new archive is not an
installed release; host activation and rollback are separate operator decisions.

The isolated host job explicitly selects off-season; ordinary callers still default to
four modes. Night validates the origin, size, strong ETag and continuous byte ranges. A
normal identity-coded public JSON profile is valid, while the staged feeds still require
gzip. Genuine errors and absent or older profile versions are not successful captures.
After three complete, consecutive, zero-progress rounds with a single outstanding failing
profile, that mode is left incomplete. Its row is retained, other useful work can finish,
and partial input cannot authorize a rankings/publications phase.

An index receipt identifies its mode and Seasonal cycle (if any). `lastPollAt` matches
the committed `last_poll_at`; `publishedAt` matches `synced_at` on an actual update,
is null on a 304, and both are null on a dry run. The host logs `published_at` for
this invocation; `synced` is the index's stored timestamp, possibly from an older run.
Under `collectors.modes`, `summaryAt`, `lastAttempted` and `lastCompleted` match
that mode's final saved `last_summary`, not totals across rounds. Zero work is valid.
A completed queue task can reuse a snapshot: only its saved version establishes a new
profile version. These receipts describe the writers, not systemd's parent/child chain.

Retain the host's existing operational controls: installed systemd service and timer,
three locks, rank policy, database identity and Seasonal fingerprint guards. Do not copy
this operator into the web service. Acceptance requires a completed invocation with exit 0,
three fresh queue reports, all 12 off-season ranking pointers, and due publication receipts;
neither an active unit nor HTTP 200 alone establishes success.

A ranking receipt must match both the current row and its stored generation
(scope, generation ID and publication timestamp). An incremental refresh can
reuse the ID and advance only the timestamp. A due average, baseline or
population publication must likewise match its writer's exact pointer. A
not-due skip preserves its prior pointer; rebuilding Regular owners is not a
new baseline publication. Neither counts as a fresh display publication.

## Verify one scheduled off-season run

This is a read-only acceptance check, not an instruction to install, rerun or reschedule
Night. Verify the **installed Night** revision and manifest, not the web revision, a PR,
or the latest build on main. Keep three verdicts separate: timer fired, writers finished,
and public readers served the result.

1. **Identify the invocation.** Use the timer and service journals for the approved
   window to distinguish a scheduled activation from a manual start. For the selected
   service invocation, keep the systemd invocation ID, start, terminal result and exit
   code. For example, `journalctl -u tarkovstats-host-night.service --since … --until …`
   finds the window; `journalctl _SYSTEMD_INVOCATION_ID=<id>` selects that invocation's
   records. An active timer or its next trigger is not execution evidence. A valid manual
   run proves the writers, not the timer. Wall-clock overlap alone does not establish a timer trigger.
2. **Follow one host job.** [The operator](night.py) launches Rust subprocesses and
   waits for their results in the same service invocation; there are no separate systemd
   child units to correlate. Match the JSON `run` field to the invocation ID throughout:
   `preflight` (revision and Seasonal fingerprint), the regular/PvE/Arena nickname
   indexes, feed staging, profiles, ranks, publications, then `complete` with
   `scope=offseason` and the same Seasonal fingerprint. Require service success and
   exit 0. Preflight alone can be `--check`. Feed staging logs its start, not a separate
   success event: the transition to profiles occurs only after its result passed. The
   guards check the locks, database identities and scope. Compare receipts against
   those same databases, before another writer changes them.
3. **Check collection.** Require three nonempty indexes and three completed profile
   queues (zero backlog/errors; feed 200 or 304), plus completed parser refresh.
   On an unchanged index the saved poll advances, not the publication: `synced` may
   belong to an older run. Dry runs count as neither. An empty queue and reusing a
   snapshot are valid, but neither proves a new profile version. For that claim check
   the actual stored version. Collection evidence depends on the installed build:
   [the collection-receipts change](https://github.com/Namsr/tarkov-stats/pull/949)
   distinguishes per-index `last_poll`, `published_at` and `synced`, and logs each
   mode’s `summaryAt`, `lastAttempted`, `lastCompleted`, `lastPollAt` and
   `feedHttpStatus` after verification. Do not
   infer exact per-writer values from timestamps if the installed operator did not
   record them.
4. **Check publications.** The exact `published` maps require an installed build with
   [rank and publication receipts](https://github.com/Namsr/tarkov-stats/pull/948).
   If a previous build omitted them, matching writer revisions are unproven; do not
   reconstruct that evidence from later database timestamps. For the 12 rank entries
   compare each `published` pair
   (`generation`, `generatedAt`) to the same scope in both `leaderboard_current`
   and `leaderboard_generations`. These are regular, PvE, and five Arena modes
   (Blast Gang, Checkpoint, Last Hero, ShootOut Duo, TeamFight) in both periods.
   Verify the configured Blast Gang ARP season in the writer's scope, not from its
   period alone. An incremental refresh can reuse a generation ID while advancing
   its time. Check three average, two baseline and two persistent progression outcomes.
   A due publication must match the new stored pair. A not-due `skipped` retains
   the old pair; regular baseline `owners_rebuilt` verifies the separate owner state’s
   saved `generated_at` and `total`, not a new baseline. Seasonal is outside this host run.
5. **Check public delivery independently.** On both tarkovstats.ru and
   tarkovstats.online, use ordinary `GET /api/leaderboard?mode=regular` and
   `?mode=pve`; for Arena provide `mode=arena&arenaMode=<mode>&arenaPeriod=<period>`
   with `before-pve` and `after-pve`. Check the expected scope, `meta.publicationStatus`
   equal to `ready`, and the exact `meta.generation` and `meta.generatedAt` from the
   selected writer. Blast Gang metadata does **not** expose the ARP season ID. Use
   authorized read-only evidence to match the web reader’s effective
   `LEADERBOARD_ARP_SEASON_ID` to the writer’s ARP season. Without that evidence the
   public Blast Gang scope remains unproven, even if its period and revision match.
   Live exclusions can change displayed counts. For other public
   surfaces compare the revision fields actually exposed; if there is no revision, or
   ordinary access is blocked, record that public delivery was not independently
   verified. An HTTP 200, health check, or earlier last-good response cannot fill a gap.

If a required link is missing or disagrees, name the unproven part. Preserve the observed
run and do not start another to make it appear complete.
