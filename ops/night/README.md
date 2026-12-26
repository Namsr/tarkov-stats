# Native Night: source and verification

The installed Night and the native website have separate release lifecycles. Source for the
off-season Linux operator and its Rust CLI is maintained here on `main`. The app's normal
CI and site delivery do not install Night, change systemd units, or run the collector.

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
