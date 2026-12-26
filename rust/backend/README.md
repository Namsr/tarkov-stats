# Rust HTTP backend

This is the first complete HTTP endpoint moved from Next.js to Rust:
`GET /api/seasonal/cohort`. Rust owns query validation, the Seasonal rollout
gate, memory and durable caches, computation scheduling, HTTP responses,
security headers and best-effort request analytics. No Node process handles
this endpoint in the native deployment path. Other application endpoints
remain in Next.js during the migration.

Build both binaries from the repository root:

```sh
cargo build --release --locked --manifest-path rust/cohort-worker/Cargo.toml
cargo build --release --locked --manifest-path rust/backend/Cargo.toml
cargo test --locked --manifest-path rust/backend/Cargo.toml
```

Run `rust/backend/target/release/tarkov-backend` (`.exe` on Windows). Supply
configuration through the process environment; this binary does not read
`.env` files. `RUST_API_BIND` defaults to `127.0.0.1:3001`; port `0` chooses an
available port. The container supervisor sets the internal Docker address.
Startup writes one JSON line to stdout:

```json
{"event":"rust_api_ready","address":"127.0.0.1:3001"}
```

`/healthz` stays responsive independently of computation. SIGTERM on Unix
and Ctrl+C stop admission, stop/reap the compute child and drain HTTP work.
Public traffic should enter through the existing Caddy hardening; no backend
host port needs to be exposed. The proxy owns the opt-in and rollback choice.

## Compatibility

The canonical route preserves the current Seasonal JSON schema and status
codes. Query parsing uses the first decoded value of duplicate keys. Numeric
account IDs and Tarkov profile links use the same validation; unknown queries
are ignored. Invalid revisions are ignored. The active Seasonal cycle and
rollout configuration use the existing `SEASONAL_*` environment variables.
GET supports HEAD; OPTIONS returns 204 with `Allow: GET, HEAD, OPTIONS`;
unsupported methods return an empty 405. The trailing-slash path redirects
with 308 and preserves its raw query, Location/Refresh headers and literal
location body (empty for HEAD). It precedes the global application headers,
matching Next; the public Caddy HSTS policy still applies. No CORS policy or new
authentication is introduced. Headers mirror the existing Next configuration.

Configuration dates support positive numeric seconds/milliseconds, ISO date,
RFC3339, RFC2822 and ISO local date-time forms. Other legacy JavaScript
`Date.parse` formats fail closed. ISO dates are UTC; date-times without an
offset use the local timezone. Operator collection keeps the existing time
gate rules; JSON-feed rollout also checks the configured collection window.

## Cache and storage

The Seasonal cache retains five-minute results, a stale result during refresh,
revision-independent fallback identities, shared in-flight work and bounded
retry delays. The in-memory LRU is limited to 2048 identities and 32 MiB of
serialized saved payloads. Durable entries interoperate with TypeScript in
`AVERAGE_PUBLICATION_SQLITE_PATH` (default `/data/average-publications.db`),
using the existing `statistics_response_cache` table and saved-value format.
Disk retention is bounded to 4096 rows / 64 MiB; individual writes over 1 MiB
are skipped. Persistence uses the same enable predicate: nonempty SQLITE_PATH
and either production NODE_ENV or AVERAGE_PUBLICATIONS_ENABLED=true.

Memory is published before a durable write, while the original cold loader
awaits the bounded best-effort storage acknowledgement. Stale callers return
immediately. Cache storage failures do not turn a computed response into an
HTTP failure. SQLite cache reads/writes run on a dedicated bounded storage
queue rather than blocking HTTP execution. The cache writer creates only its
own existing cache table. The analytics writer appends compatible request
facts to an already initialized `request_events` table at
`ADMIN_ANALYTICS_SQLITE_PATH` and logs/backoffs if that table is unavailable.
It does not create or migrate the analytics schema.

The progression database must already be initialized by the existing setup.
The compute binary keeps progression data read-only and never creates or
migrates it. Missing/uninitialized storage returns the documented 503 rather
than emulating TypeScript's first-ever lazy bootstrap. No request is forwarded
to Next.js to initialize a database or perform business logic.

`tarkov-backend init-players-core-schema STAGED_SQLITE_PATH` creates
only the cross-section profile tables, their local tombstones, views, and
query indexes. Use an owned staging directory with writers stopped. The
path should not exist. On Unix a single-link zero-byte file is also allowed.
The command refuses nonempty files, links and SQLite sidecar paths or
neighbors. An interrupted attempt can leave a zero-byte reservation or a
journal. If anything remains other than an allowed zero-byte file, use a
new staging path rather than retrying, removing files, or treating the old
path as a valid database. This is not an upgrade or automatic HTTP hook.
Favorites, nickname directories,
leaderboard journals, Regular risk owners (including their auxiliary index),
Arena analytics and progression storage are separate. A cold Regular cohort
read and PvE profile publication can use these tables, but a full Regular
profile publication still needs its separate risk-owner schema.

## Bounded compute

`RUST_COHORT_BIN` selects the existing Rust JSONL compute binary; by default it
is `rust/cohort-worker/target/release/tarkov-cohort-worker` relative to the
current directory (`.exe` on Windows). Optional `RUST_COHORT_ARGS` is a JSON
array of executable arguments for a compatible worker. Jobs have one active
slot and at most eight admitted jobs including that active job. FIFO wait is
included in the default 15-second deadline. `RUST_API_COMPUTE_TIMEOUT_MS` can
shorten that budget; values above 15000 are clamped. The existing optional
`DYNAMIC_COMPUTE_TIMEOUT_MS` still bounds the cold cache wait separately.

The worker is long-lived and runs at the existing low priority. Crashes,
malformed/oversized replies and deadlines kill/reap it; following live jobs
start a fresh worker. Frames are bounded to 64 KiB requests and 1 MiB replies.
A single client's disconnect does not cancel work shared with another caller.

This process's queue is separate from the remaining Next.js cohort queue;
it does not preserve a global one-active-job limit across both processes.
Enable the proxy route only after mixed-load latency, errors and the existing
web-container resource budget have been checked. The frontend URLs stay the
same. Structured request/worker events include the selected backend, phases
and allowlisted identity fields, never cookies or arbitrary query strings.

## Homepage coverage

`HOME_COVERAGE_API_UPSTREAM=web:3001` selects the Rust route for
`/api/home/coverage`. The default `web:3000` uses Next. Rust reads published
counters and ban IDs from the existing SQLite files in read-only mode, with the
existing null fallbacks and 60-second public cache policy. Switching the selector
requires coordinated recreation of web and Caddy. Both the current and rollback
images must support capability label `org.tarkovstats.rust-home-coverage=v1`.

### Native homepage coverage sampler

The native background process uses the same published metadata as the Axum
homepage coverage route, and writes the existing `home_coverage_daily` and
`home_coverage_counter_state` tables. It does not read player payloads, change
the nickname indexes, or collect bans.

- `tarkov-backend sample-home-coverage --once` samples once. It prints the
  committed window or exits nonzero without replacing it.
- `tarkov-backend sample-home-coverage` samples immediately and once per
  minute; use a single scheduled instance. Failed samples leave the last
  committed data in place and the next tick retries naturally.
- The progression database must already exist. For parity tests on scratch
  SQLite files, `--once --at-ms <millis>` supplies a deterministic timestamp.

Paths remain `SQLITE_PATH` and `PROGRESSION_SQLITE_PATH` (with the existing
`PROGRESSION_DB_PATH` fallback). This change does not switch the supervisor,
Docker or production timer to the native command.

## Player progression timeline

`PROGRESSION_TIMELINE_API_UPSTREAM=web:3001` selects the Rust reader for
`/api/progression/timeline?view=home`. The full view continues through Next,
which also serves the compact view by default. Rust reads the existing
progression history and durable cache and preserves the compact response. Web and Caddy must be recreated together when
switching. The candidate and rollback images must carry the capability label
`org.tarkovstats.rust-progression-timeline=v1`.

The [paced Linux comparison](https://github.com/Namsr/tarkov-stats/actions/runs/47020375815)
with a 150 ms interval showed lower Rust p95 in every tested mode and view. In
both [back-to-back Linux rounds](https://github.com/Namsr/tarkov-stats/actions/runs/47016617789)
at 0.5 CPU, the full Regular view had higher Rust p95 on cache hits and misses.

## Persistent snapshot normalization

`tarkov-backend normalize-persistent-progression PATH regular|pve AID`
normalizes one stored PvP or PvE profile inside a single SQLite transaction.
It maintains the Moscow calendar date, interval/reset status, current profile,
ban/exclusion flags and personal normalization revision, without fetching or
replacing raw profiles. The schema must already exist. A missing identity is
a no-op; a held write lock yields the retryable exit status 75. This command
does not publish population averages or switch any existing service.

The same native normalizer also runs inside
`tarkov-backend capture-persistent-snapshot PATH regular|pve < snapshot.json`.
This takes one already-normalized snapshot (`aid`, `upstreamUpdatedAt`,
`capturedAt`, `achievementIds`, `stats`) up to 8 MiB on stdin. The native
writer records or repairs it and refreshes only the corresponding personal
history, atomically. It honors the existing `STORAGE_JSON_COMPRESSION` opt-in.
It does not fetch upstream data, write the separate cross-section database
or invalidate publication jobs. No CI, supervisor or HTTP route selects it
automatically yet.

## Local Persistent profile parser

`tarkov-backend parse-persistent-profile < source.json` accepts a raw public
profile and an optional supplied experience table as `{profile, levels}`.
It produces the existing stored `stats` DTO and the separate PvE cutoff
decision. The parser does not fetch references or profiles, write SQLite or
switch any routes. Missing exact PMC counters stay distinct from zero.

`tarkov-backend capture-public-profile PATH regular|pve AID EXPECTED_VERSION < source.json`
connects that parser and the persistent snapshot writer. It accepts the same
raw profile and optional level table, plus optional `capturedAt`, from stdin.
It verifies the requested identity and observed feed version before opening
SQLite, preserves the one-second timestamp tolerance and PvE activity gate,
and records only the requested persistent scope. This command does not fetch
the source, update the separate players database or switch the HTTP provider.

`tarkov-backend publish-public-profile PLAYERS_PATH regular|pve AID EXPECTED_VERSION < source.json`
writes the separate cross-section of current player data. It composes the same
verified raw payload, respects local exclusions, source versions and
`MAX_PLAYERS`, and updates the nickname directory and Regular achievement
ownership in a single transaction. It requires the existing players schema.
For the current write order, record personal history with
`capture-public-profile` before publishing the latest view. A failed
publication can safely be retried after that existing history commit.
Neither command changes an active service or proxy selection.

`tarkov-backend profile-levels` is the native reader for the public XP
reference. It validates a complete bounded version and uses the same bundled
2026-07-22 table as the legacy parser when the source is unavailable. Use
`--offline` to print the bundled version without the network or
`--from-stdin` to validate an already downloaded reference. It does not update
any profile or start a scheduler.

`tarkov-backend sync-persistent-profile PROGRESSION_DB PLAYERS_DB regular|pve AID EXPECTED_VERSION`
runs the native single-profile tracked update from the static public source,
including existing history-first writes, the current profile publication and
the existing best-effort average-publication dirty marker when enabled.
It reads the bundled XP reference by default; `--live-levels` explicitly
requests the live reference for a standalone run. For caller-cached levels
and fixture replay, `--from-stdin` uses a supplied `{profile, levels, capturedAt}`
envelope and never contacts the network. The history/current DB transactions
are separate, so a failed current write can be retried after history commits.
None of these commands switches the web service or scheduled worker.

The internal Axum `POST /api/operator/pve/profile-sync` runs the same native
pipeline with the existing operator Bearer and fixed public PvE source,
using the bundled (versioned) level table just as the current PvE operator
does. Existing response states and capture receipt remain compatible; a
tracking version conflict does not touch either database. This path does not
change Caddy routing or enable the Rust handler on production by itself.

## Scheduled progression aggregates

Set `RUST_PROGRESSION_AGGREGATES_ENABLED=true` in the daily publications service
environment, using the updated wrapper. The wrapper forwards the flag only to
the progression job. After schema initialization and Regular normalization,
that job uses `RUST_API_BIN` for each refresh. An unset flag selects TypeScript.

On an initialized database, the command can also be run directly:

    tarkov-backend refresh-progression-aggregates PATH MODE CYCLE [BUCKET]

Omit `BUCKET` for a full scope refresh. The command prints interval and aggregate
counts and the resulting materialization generation. Exit 75 signals a
retryable SQLite lock. The exact SQLite comparison runs as part of
`tests/progression-materialization.test.mjs` when the release binary is built.

The separate one-shot command **reconcile-pve-profile-feed PLAYERS PROGRESSION**
fetches the fixed public PvE updated feed and updates the existing lease, queue and
feed validators without Node. It checks the raw feed before obtaining the queue
write lock, attaches progression read-only, and honors the same queue lease as
the old collector. With **--from-stdin** it reads a local fixture instead of using
the network, clears prior HTTP validators and does not create missing database
files. This command handles queue reconciliation only; it does not fetch player
profiles, seed a new history DB, drain the queue, or change the current schedule.

**drain-pve-profile-queue PLAYERS PROGRESSION** processes that SQLite queue
with the same lease and 4:1 fresh/debt ordering. It uses the public PvE
profile source and Rust snapshot writer directly, with no operator bearer or
HTTP to the site's backend. It respects the existing PvE request rate,
retry and run budget variables (including **PROFILE_QUEUE_DEADLINE_MS**).
This is an executable migration slice, not an enabled scheduler; fresh-DB
baseline bootstrap is still separate.

**seed-pve-progression-baselines PLAYERS PROGRESSION** bootstraps the existing
PvE history schema from stored player profiles. It refuses to create missing
database files, does not replace existing histories or invent intervals for a
single baseline, and commits new snapshots, normalizations and the refreshed
population aggregates together. The current players database is read-only.

**sync-pve-profiles PLAYERS PROGRESSION** runs all three native phases under
one existing PvE queue lease: optional first-run seed, conditional feed
reconciliation, then paced profile capture. It updates the legacy operational
summary in SQLite only after an accepted feed. Feed and profile requests share
the run deadline; a bootstrap still performs one atomic local rebuild, so plan
a separate scratch rehearsal on large restored data before the first live run.
The Docker/systemd schedule and existing Next routes are not changed here.

**drain-regular-profile-queue PLAYERS PROGRESSION** processes the existing
Regular PvP SQLite queue under its own legacy lease and **REGULAR_PROFILE_SYNC_\***
settings. It loads the live XP reference at most once per invocation (with
the bundled reference available offline on error), fetches public profiles
directly, and stores the upstream version for an expired conflicting target
so the next drain does not retry it until feed reconciliation changes the row.
This command does not switch the old mixed operator HTTP route, poll the
Regular feed, or enable any schedule.

**reconcile-regular-profile-feed PLAYERS PROGRESSION [--from-stdin]** is
the corresponding Regular PvP queue producer. Preserves tracked old
versions and first-snapshot candidates, excludes blocked IDs, and retries
deferred stale versions at most once per Moscow calendar day unless the feed
or stored snapshot advances the version. HTTP validators and queue changes
are committed together. Existing PvE history and schedules are unaffected.

**sync-regular-profiles PLAYERS PROGRESSION** runs the complete Regular PvP
collection under a single existing queue lease: conditional feed poll, paced
direct profile capture, and the existing SQLite coverage/deferred summary.
The queue feed and profile requests share a deadline. Unlike the PvE variant,
Regular has no baseline import from its current player rows: the first history
snapshot comes from the source profile. Deployment and schedules are unchanged.

**parse-arena-profile < profile.json** parses public Arena profile objects
without Node. The output separates the complete legacy/public stats envelope
from its raw Arena counter groups (stored under a TypeScript symbol in the old
parser). Includes the current named modes, sparse-overall rules and exact
zero-versus-missing behavior. This is a bounded parser only, with no network
requests, database writes, or routing changes.

**store-arena-normalized DB [--captured-at EPOCH_MS] [--lease-owner OWNER]**
writes all six normalized Arena mode rows and immutable history in one
existing-DB transaction. It uses the raw Arena parser, preserves prior
history/current-version ordering, skips excluded accounts, and checks an
optional current lease in the write transaction. This is only the normalized
storage writer: it does not touch the cross-section profile, search index,
risk or average publications, run a collector or enable any schedule.

**publish-arena-profile DB AID EXPECTED_UPDATED_AT [--captured-at EPOCH_MS]
[--lease-owner OWNER] < profile.json** writes the full version-checked Arena
profile to an existing SQLite DB. Current profile, search nickname, normalized
mode rows and immutable history share a writer transaction. The Arena
average dirty flag is marked best-effort only after that commit, never on a
rejected profile. Does not fetch, change shared HTTP routing or enable schedules.

Native forced profile captures use the existing public source with a unique
request version and no-store headers. A version from updated.json is a lower
bound for rejecting stale replies, not the CDN cache key for the fetch.

**sync-arena-profile DB AID EXPECTED_UPDATED_AT [--lease-owner OWNER]**
fetches one fresh profile from the public Arena source and invokes the
same version-checked atomic writer. If a collector lease is supplied, it
must still be held before the network request and at the database commit.
No Next backend, bearer or user-facing routing is involved; there is no
scheduler activation.

The mixed operator write endpoint **POST /api/operator/profile-refresh/sync**
is also implemented in standalone Axum for Regular, PvE and Arena. It keeps
the existing Bearer and no-store contract, checks Arena leases both before
fetching and during the write, and shares a bounded native XP cache for
Regular/PvE. The normal site proxy is not changed by this implementation.

**drain-arena-profile-queue PLAYERS** processes an already initialized
Arena queue without the old internal HTTP backend. It retains mode/schema
version checks, current six-row filtering, exclusive lease, bounded
concurrency, global request pacing, retry/deadline and completion cap.
This command does not create/poll the Arena feed or switch the schedule.

**reconcile-arena-profile-feed PLAYERS [--from-stdin|--index-only]** fills
the existing Arena queue from the public conditional feed and untouched local
index. It keeps old-parser and already-complete rows distinct, preserves HTTP
validators during a source outage while still admitting eligible indexed
accounts, and commits accepted feed metadata and queue changes together.
This does not download the index, drain the queue or enable scheduling.

**repair-arena-parser-history PLAYERS** reparses legacy Arena v2/v3/v4
rows from their saved raw counter groups without contacting the upstream.
It keeps historical rows and capture timestamps, queues unverifiable or
mixed versions for a separate fresh capture, and retries publication
notification before setting the migration-complete marker. It does not
touch cross-section profiles or enable any schedule.

**sync-arena-profiles PLAYERS [--index-only]** runs Arena offline repair, feed
reconciliation, and queue drain with a single fenced SQLite lease and a single
run deadline. It uses the existing Arena index and reports when that index is due
for a separate refresh; this command does not download it. It writes coverage,
backlog and last-run metadata for the existing operator dashboards. The
index-only option avoids a feed request, not the fresh individual profile
requests for queued accounts. No schedule or routing is switched.

**parse-seasonal-profile** reads a bounded JSON envelope containing
`profile` and explicit cycle/contract `options`. It validates Seasonal
timing and exact counters using the confirmed profile format and exposes
the storage-only portrait fields as ordinary JSON for native callers.
An omitted achievement list remains different from a known-empty one.
This decoder does not contact the network, write SQLite, or enable any route.

**capture-seasonal-profile PROGRESSION** accepts the confirmed Seasonal
profile envelope on stdin plus an account and exact expected version. It
uses the installed Seasonal SQLite schema and existing cycle only, and
commits the profile, nickname index, snapshot and interval together.
The standalone command does not fetch, notify scanner/average workers, or
enable scheduling and HTTP routes.

**record-seasonal-capture PROGRESSION PLAYERS CYCLE AID inserted|duplicate
[OBSERVED_AT]** records a captured account in the Seasonal candidate and
longitudinal panel tables, with trusted public playtime and current
eligibility. It reads the public players DB without modifying it and does
not claim scanner tasks or make network requests. The current Seasonal
SQLite schema and its cycle must already exist.

The standalone Axum **POST /api/operator/seasonal/profile-sync** route
runs a confirmed, active Seasonal feed capture. It checks the existing
operator bearer, resolves the configured public source without forwarding
that token, and writes SQLite capture and lifecycle results together.
Average publication is marked after commit, only for a new snapshot.
The Caddy default and any live route selection remain unchanged.

**drain-seasonal-profile-queue PROGRESSION [PLAYERS]** drains an already
populated active Seasonal JSON-sync queue, with versioned rows, fresh/debt
selection, exact snapshot short-circuit and public-only fetches. The
existing cycle lease is checked in the capture transaction. There is no
call to an HTTP operator, no Node fallback, no feed polling and no timer
activation.

**poll-seasonal-profile-feed PROGRESSION [--from-stdin]** reconciles the
confirmed Seasonal feed with the cycle's existing nickname index. It
accepts delayed updates for tracked players and older-index backfill
without admitting stale unknown accounts from the feed. Network failure,
truncation or transaction failure cannot replace prior poll validators.
It only populates the queue; there is no timer or routing activation.

**sync-seasonal-profiles PROGRESSION [PLAYERS]** reconciles the confirmed
feed and drains the versioned queue with one deadline and one cycle lease,
using the already loaded Seasonal index. It records the same coverage,
freshness, backlog and materialization keys as the old collector. It reports
whether the optional cohort covering index exists rather than building the
index during collection. It does not schedule itself or switch production.

Standalone Axum also handles **POST /api/operator/seasonal/ban**. Existing
operator authorization, evidence, active lease, account, mode and cycle checks
apply. A confirmed Seasonal record and panel membership change atomically; the
route does not globally ban an account or remove its history. Production route
selection is unchanged.

**prepare-seasonal-scanner PROGRESSION PLAYERS CYCLE [OBSERVED_AT]** prepares
the optional manual Seasonal scanner without Node. It starts one batch of
daily requeues per Moscow day and discovers a bounded deterministic page
from the existing public player index. Candidate/task changes and cursor
advance are atomic for each page. This does not automatically claim work,
switch the JSON collector, or schedule the manual scanner.

Standalone Axum **POST /api/operator/seasonal/run** handles authenticated
manual scanner claims and outcomes. It leaves the confirmed JSON feed in
sole control when that mode is enabled. Atomic lease checks protect active
runs, stop a run after five systemic errors and preserve the existing
linked-PvP/profile follow-up queue. No route selection or timer changes.

**associate-seasonal-pvp PROGRESSION PLAYERS CYCLE AID [OBSERVED_AT]**
applies an already stored public Regular PvP snapshot's playtime and
achievement IDs to the Seasonal enrichment fields. The Regular database is
read-only; the version-monotonic link, candidate and panel update are one
transaction. Seasonal combat history and other cycles stay unchanged.

Standalone Axum handles **POST /api/operator/seasonal/profile** for the
optional manual scanner, independently of the JSON collector route. Both a
submitted Seasonal payload and a linked Regular PvP lookup require a
matching live task lease, checked again in SQLite before writing. The linked
public projection may commit before the Seasonal transaction because they
live in separate database files; a versioned retry is safe. No production
route selection or scanner configuration changes.

**manage-seasonal-refresh PROGRESSION** accepts a bounded JSON job on stdin
with explicit cycle, owner and action (claim, restart, release, lease or
outcome). It operates the existing targeted refresh candidate queue with
version order, exclusion filtering and exact lease fencing. It does not
fetch profiles or enable the HTTP refresh route by itself.

Standalone Axum **POST /api/operator/seasonal/refresh** handles explicit
progression refreshes. It honors candidate ownership and validates the
confirmed upstream profile. New history and queue completion share a
transaction; an already saved eligible Seasonal profile can satisfy the
same job when the source fails. No Node or production routing change.

**read-seasonal-profile PROGRESSION CYCLE AID** reads one durable Seasonal
profile and its exact matching snapshot from SQLite, without contacting
the upstream or producing data for another cycle. Current and historical
portrait fields preserve the distinction between unknown and empty, and
an unmatched older snapshot does not add stale skills or achievement data.
No public profile endpoint or routing changes in this command.

**render-seasonal-profile PROGRESSION CYCLE AID** assembles the existing
Seasonal base portrait and comparison metrics from the read-only native
profile. It preserves current UI labels, nullable versus zero counters, and
the overview/comparison K/D distinction. No external reference lookups,
live risk evaluation, HTTP route or frontend changes.

**render-seasonal-enriched PROGRESSION REFERENCES CYCLE AID** adds the
already published Seasonal achievement sample and the cached achievement
labels/images and weapon mastery thresholds to the native portrait.
It reads only the explicitly selected local files, preserves the 30-player
display floor and refuses untrusted image hosts. It makes no network
request and does not overwrite the reference cache.

**sync-weapon-mastery REFERENCES [--force|--from-stdin]** validates and
atomically replaces the versioned mastery reference from the official
handbook, or from a supplied local JSON fixture. It keeps the last known
good cache on upstream failure and skips the network while the cache is
fresh. It does not enable scheduling or a production route.

### Review the physical native Caddy target before a deployment

The existing Caddy selectors are logical `web:3000` or `web:3001`.
To test the split-service topology, adapt the normal Caddyfile with the chosen
selectors, then run `tarkov-backend stage-caddy-native-upstream rust-api:3001`
against that JSON on stdin. The command adjusts only native reverse-proxy dials
(including retry routes), leaves web and admission unchanged, and rejects an
unselected or invalid configuration. The output must pass `caddy validate`.
This is a staging tool, **not** a reload/install action. A deploy must separately
check the selected physical service, not an unrelated healthy in-web instance.

### Isolated About SSR

After building the verified Rust UI assets, run Axum on an isolated bound
address with `RUST_ABOUT_SSR_ENABLED=true` and an explicitly approved public
`RUST_ABOUT_CONTACT_ADDRESS` (use a synthetic address in tests). `GET /about` then returns
localized HTML using the existing shared shell; selectors for Arena remain
independent. The title, CSS, translations and contact links are shared with
the old site. `HEAD` is bodyless and trailing slash normalization preserves
the query. The server verifies the UI manifest before announcing readiness.
No live Caddy rule, environment default, or automatic rollout is changed.
The shell still expects same-origin auth, telemetry and static assets; this
is a single-page SSR slice, not a fully Node-free runtime image.

### Native AXIS worker

`tarkov-backend run-axis-worker` runs the standings and archive collectors together on a 30-second tick. Each collector keeps its existing SQLite lease and refresh cooldown. The worker stops on SIGTERM, and a failure in one stream does not block the other. Use `--once` for a single run, or `--once --dry-run` to fetch and verify without updating SQLite.

The command requires the initialized AXIS tables at `ADMIN_ANALYTICS_SQLITE_PATH`; it does not create or migrate the database. Existing deployment schedules and public routing are unchanged. The two optional fixture URLs must both be explicit loopback addresses.

### Optional packaged AXIS OCR rehearsal

`ops/Dockerfile.rust-ocr-staging` is an unpublished AMD64 Debian/glibc
candidate on top of the native AXIS intake. The current Alpine/Next deployment,
compose, runtime routes and scheduler do not reference it. It locks matching
builder/runtime base image digests, verifies the two native upstream downloads
and includes their license/source notices with the checked-in model. The shape
and revision of a synthetic scoreboard are checked by the dedicated pull-request
workflow inside the final image without network, under UID 1001 and with PATH
empty for OCR, at one CPU and 768 MiB. GitHub does not push this image.

To rehearse on an AMD64 Docker workbench (not the VPS):

```sh
docker build --platform linux/amd64 -f ops/Dockerfile.rust-ocr-staging -t tarkovstats-native-ocr:local .
node scripts/smoke-native-ocr-image.mjs tarkovstats-native-ocr:local
```

This gate tests packaging, not real screenshot acceptance, public routes or a
production budget. The browser, Discord and moderator AXIS submission selectors
remain off unless deliberately enabled through a separate rollout.

### Persistent player comparison HTTP

`RUST_PERSISTENT_COHORT_API_ENABLED=true` opts the standalone backend into
the Regular and PvE modes of `GET /api/average/cohort`. It reads the saved
progression snapshot first, and only if absent uses a non-forced read from the
public Tarkov.dev profile CDN. It never writes profiles or starts a Node worker.
The shared 60-second comparison cache keeps the last good response during a
refresh and validates the identity as it restores from SQLite. The standalone
Arena opt-in remains separate; the site proxy and production defaults are
unchanged.

### Private favorite statistics

`tarkov-backend init-favorites-schema EXISTING_PLAYERS_SQLITE` is an explicit
offline operation on Unix only. Use a private, standalone, checkpointed
staged copy with all writers stopped. It requires a regular file with exactly
one hard link and refuses existing WAL, SHM and rollback-journal sidecars
before opening the file. No HTTP startup or request runs it.
It installs only the favorites table and lookup index in
an empty SQLite file or players database, or adds regular/persistent defaults
to the original six-column global-key table without replacing rows. Only the
known DDL variants are supported. It refuses dependent schema objects,
unexpected constraints and indexes, unfinished rebuilds, and multiple main
favorites per owner. Existing rows must use the integer and UTF-8 text types
the native route can read. A mode-specific composite key is not deduplicated.
The existing HTTP behavior is unchanged: on the original six-column table,
`GET /api/favorites` fails while PATCH and DELETE can still work.
This is not a full players database bootstrap or a production restore check.

`RUST_FAVORITE_STATS_API_ENABLED=true` opts the standalone backend into
`GET /api/favorites/stats`. It validates the current signed session, reads only
that account's favorites, and never shares the private response through a cache.
The Regular, PvE, Arena and Seasonal rows use the existing stored contracts.
Only Regular and explicitly refreshed Arena rows may fetch a public profile,
with two active fetches per response and a ten-second refresh budget. Started
atomic writes use the existing Rust publishers. Deployment routing is unchanged.

### Standalone Arena player profile

`RUST_ARENA_PROFILE_API_ENABLED=true` opts the standalone backend into
`GET /api/player/profile?mode=arena&aid=...`. This covers saved or incomplete
legacy rows, public cold reads, both refresh policies, Arena TSR and display
risk. Same-account source reads and risk work are coalesced; normal refreshes
return the saved profile while a bounded re-fetch runs in the background.
Other modes intentionally return unavailable on this opt-in service.
Do not globally switch the site's player profile route while these modes
still need a separate native handler. Existing production routing is unchanged.

### Manual admin bans

`RUST_ADMIN_BANS_API_ENABLED=true` enables the native manual ban and restore
routes for the existing verified administrator and allowed site origins. The
admin and ban databases must use durable rollback journals. Their authority
and audit commit first; the players/progression WAL mirrors are repaired
separately after the write and on backend startup. No journal mode is changed
and no profile history is deleted. This opt-in does not switch site routing.

### Persistent player profile projection

`tarkov-backend render-persistent-profile` reads a bounded JSON object on stdin
and emits the shared, public PvP/PvE `comparisonStats` and `viewModel` DTOs.
The input carries `aid`, `mode`, `cycleId`, normalized `stats`, and optionally
an upstream `profile`, ordered `achievementIds` for stats-only saved rows,
`capturedAt`, and a previously sanitized public `risk` projection. It performs
no fetches or writes. It preserves unknown vs. zero counters, the existing
Regular/PvE survival visibility differences and achievement/skill order.
Publication enrichment and routing remain separate; this does not enable PvP
or PvE on the optional native player-profile endpoint.

Pass `--enrich-local` to join the existing mode-specific SQLite achievement
publication and the shared regular reference files. The command keeps owner
counts separate by mode, omits sample percentages below 30 eligible players,
uses the regular-language metadata and never downloads reference files. It
keeps the existing Seasonal projection/enrichment CLI behavior.

### Regular PvP statistical risk

The offline `tarkov-backend score-regular-risk` command reads bounded JSON
`{ stats, baseline?, achievements?, peers?, center?, excludeAid? }` from stdin
and emits the exact Regular model's baseline and score. Provided peers are
capped at 2,000; a matched baseline can also be supplied. The model preserves
invalid/unknown evidence, independent cohort windows, the Kappa family, and
existing statistical weights. It has no production routing, moderation
write, ban action, or database dependency.

Use `tarkov-backend refresh-regular-risk AID [EVALUATED_AT]` for a dry run from
an already captured Regular profile, bounded matched neighbors, and indexed
achievement owners. Add `--publish` to update only the existing Regular risk
evaluation when no newer profile or evaluation has won. The command never
creates the database, initializes schemas, changes reviews/bans, or enables
automatic refreshes. Missing schemas and invalid snapshots fail explicitly.

Set `RUST_REGULAR_PROFILE_API_ENABLED=true` to opt into the complete Regular
branch of `GET /api/player/profile`. It serves stored history or the canonical
public source, persists new captures after the response, and refreshes the
same Regular statistical risk from native code. Force without `wait=1`
returns the retained snapshot; explicit waiting can use it when the source
fails. It shares the profile ingress with the separate Arena flag; disabled
modes are not executed or delegated to Node. No default proxy or deployment
settings are changed.

`tarkov-backend score-nonregular-risk` compares the PvE and Seasonal scoring
paths offline with input `{ mode, stats, baseline?, achievements? }`.
It preserves the PvE usable-cohort gate, Seasonal validity and its separate
achievement clock, event exclusions and factor ordering. This command neither
reads/writes databases nor enables any new scoring or route in a deployment.

`tarkov-backend refresh-pve-risk AID [EVALUATED_AT] [--publish]` computes
the PvE estimate from the last trusted `mode_players` snapshot, its own
PvE cohort, and the published PvE achievement sample. Dry-run is default;
`--publish` updates only the version-fenced PvE risk row. Nothing is made
public, scheduled, or migrated by this command.

Set `RUST_PVE_PROFILE_API_ENABLED=true` to opt into the PvE branch of the
same endpoint, independently of Arena and Regular. It uses the PvE-only
snapshot/risk and preserves the cold profile's skill cutoff and mode not found
summary. Stale results never invoke Next. Supported newly captured snapshots
refresh risk in Rust; profiles that do not meet the capture contract are
shown from the public upstream without publishing a new evaluation. Proxy,
default flags and production are unchanged.

`tarkov-backend seasonal-risk-owners CYCLE [EXCLUDE_AID]` assembles an
offline, read-only Seasonal achievement reference from the latest eligible
snapshots in the requested cycle. It excludes both the target and excluded
players, retains known zero-hours/missing unlock dates, preserves the owner
percentile thresholds, and never creates database files. It does not publish
a score or activate a cycle.

`tarkov-backend refresh-seasonal-risk CYCLE AID [EVALUATED_AT] [--publish]`
calculates the Seasonal risk from a trusted saved profile, its own current
cycle's neighbors and prepared achievement owner samples. It is dry-run by
default. Persistence requires the configured active cycle, an unchanged
source profile, and a version-fenced existing risk table. Archives, reviews,
bans, proxy configuration and scheduling are untouched.

Set `RUST_SEASONAL_PROFILE_API_ENABLED=true` to opt into active-cycle Seasonal
profiles on the same endpoint. It reads a saved compatible portrait, validates
and captures public upstream changes when requested, keeps the saved result
on transient source failure, and schedules native Seasonal risk and scanner
bookkeeping. Requires a configured and already initialized cycle. Does not
publish archived cycles or turn on any proxy/deployment setting.

GET /api/seasonal/progression preserves the former cumulative/tempo/form API behind the full active-cycle gate. It uses stored tempo/form scores and exact nearby playtime windows, with distinct revision-aware caching and at most one expensive read. The separate combined Timeline API and its publisher are unchanged.

write-leaderboard-snapshot EXISTING_SQLITE INPUT_NDJSON is a local native
full-generation commit for a staged, immutable candidate stream. The stream
starts with scope, metadata, startedAt, generatedAt, expectedCurrent (a
generation/generatedAt pair, or null for initial publish), and optional
sourceCursor. It contains candidate member/order or standalone order frames,
then exactly one final end:true frame. Live pointer, cursor, retention, ranks
and state commit atomically. This does not select source rows or replace the
currently scheduled materializer.

write-leaderboard-delta EXISTING_SQLITE INPUT_NDJSON reuses the bounded staged
format but requires an existing generation token. Every change has an aid, a
member or null (remove), and that member's orders without ordinal values.
Only changed sort keys are reranked; a revision-only change preserves rows.
The current generation remains the same while its revision timestamp, updated
rows, state and cursor advance atomically. Formula changes require a full run.

materialize-leaderboard-candidates is a pure native candidate exporter from
NDJSON source rows: supply config/formula on the first line and a normalized
source row per following line. It produces the same player statuses, metadata,
scores, and comparator keys used by the full writer. It neither selects
SQLite source rows nor advances a generation or schedule.

read-leaderboard-standard-source MODE SQLITE_PATH [AID] reads the saved Regular
or PvE leaderboard source in source order using a read-only connection. It
preserves the known-parser mask, exact PMC counts, activity, exclusions, source
revisions and older PvE JSON fields. It neither contacts upstream nor creates a
database.

`publish-leaderboard-standard MODE SOURCE_SQLITE PUBLICATION_SQLITE ACTIVITY_CUTOFF_MS
MINIMUM_SAMPLE` performs an explicit full recalibration for one Regular (`regular`)
or PvE (`pve`) scope. It requires two distinct existing files and uses one
read-only source transaction for exclusions, journal cutoff, medians and
candidate projection. It publishes only to the separate output database, where
the existing generation remains available if writing fails. Exclusion changes
and null calibration values follow the production formula; persisted formula
and order are readable by the existing consumers. It never invokes Node,
modifies source SQLite, or changes the scheduler. This is not yet a replacement
for the existing automatic selection of full versus incremental publication, or
for Arena/Seasonal generation.

`install-leaderboard-profile-journal EXISTING_PLAYERS_SQLITE` explicitly prepares
the existing Regular/PvE/Arena source journal without running Node. It installs
or repairs the same profile-change triggers as the old publisher in a single
transaction. Incompatible source/schema fails without any changes; a current
journal causes no writes. A repaired or new trigger increments the native
journal revision and reports `fullRebuildRequired`: a profile may have changed
while the old trigger was inactive, so rebuild the affected scopes before
consuming more deltas. This does not run on startup, start a publisher, modify
the Seasonal journal, or change any schedules.

`refresh-leaderboard-standard MODE SOURCE_SQLITE PUBLICATION_SQLITE ACTIVITY_CUTOFF_MS
MINIMUM_SAMPLE` selects full or incremental publication for Regular/PvE without
Node. Run the separate journal installer first. A changed exclusion list or
configuration, a repaired journal, or a newly available reference forces a
full recalibration. Otherwise it reuses the saved reference and refreshes only
the affected player records, keeping atomic global rank ordering and the
source cursor. An incompatible/stale source journal fails explicitly and
does not publish. No current process or schedule calls this command.

`read-leaderboard-seasonal-source CYCLE PROGRESSION_SQLITE PLAYERS_SQLITE [AID]`
exports saved Seasonal ranking candidates from two existing read-only
databases. The explicit cycle or optional AID never selects data from another
cycle. Global and Seasonal exclusions and confirmed bans all apply; the latest
qualifying prestige snapshot is selected within the requested cycle. This
command neither recalculates nor publishes a leaderboard.

`install-leaderboard-seasonal-journal EXISTING_PROGRESSION_SQLITE` explicitly
installs or repairs the Seasonal profile and prestige triggers. It preserves
all saved rows, profile/season change IDs and the independent non-Seasonal
journal. A missing or changed trigger sets a distinct Seasonal revision in
the same SQLite commit so publishers know to rebuild before trusting deltas.

`refresh-leaderboard-seasonal CYCLE PROGRESSION_SQLITE PLAYERS_SQLITE PUBLICATION_SQLITE
ACTIVITY_CUTOFF_MS MINIMUM_SAMPLE` applies the configured active-cycle gate
and its start time, then performs full or incremental native publication. An
archived cycle cannot be selected in place of the configured one; other scopes
are left alone. Global/Seasonal exclusions and confirmed bans invalidate the
current baseline; profile and prestige deltas otherwise reuse it. The
progression and global exclusion databases are both read-only.

`read-leaderboard-arena-source MODE_OR_TABS PERIOD PLAYERS_SQLITE SCAN_CUTOFF_MS
[AID]` reads saved Arena candidates or tab counts from the existing authors'
players database. The requested before/after era applies both to the selected
mode and to the player's overall snapshot. An archived mode is ordered by
upstream version, then parser version. This is read-only and preserves the
existing handling of compressed historical ARP.

`publish-leaderboard-arena PLAYERS_SQLITE PUBLICATION_SQLITE ACTIVITY_CUTOFF_MS
MINIMUM_SAMPLE LAST_HERO_MIN ARP_SEASON_ID ARP_CONFIRMED` performs a manual full
Arena recalibration. The five modes and two before/after eras plus the shared
cursor publish in one transaction. Source snapshots stay read-only, and a
failure late in any scope leaves all published scope pointers and the cursor
unchanged. This does not yet auto-select incremental updates for Arena.

`refresh-leaderboard-arena` accepts the same arguments as
`publish-leaderboard-arena` but requires the installed profile journal and
chooses full or incremental refresh for each scope. It reads a single source
change window and never commits only part of the resulting ten-scope update.
Configuration/exclusion changes, journal repairs and a newly available
calibration require a full refresh for the affected scopes.

`verify-sqlite-backup EXISTING_SQLITE` checks a staged database read-only with
SQLite `quick_check` and verifies every Arena history entry's referenced gzip
chunk and storage envelope. Ordinary legacy text is treated as opaque, as
before. A damaged reference, envelope, or SQLite file fails without printing
row contents. This does not create, retain or publish a backup.

`archive-sqlite-backup SOURCE_SQLITE NEW_ARCHIVE_GZIP [RESERVE_BYTES]` creates a
verified backup of one database on Unix. It snapshots committed WAL data,
quick-checks SQLite and Arena history, then compresses and verifies gzip
before exposing a new archive. Private staging and atomic no-clobber
publication protect earlier archives. It defaults to a 1 GiB free-space
reserve and rechecks during compression. It neither manages backup sets,
removes prior backups, nor changes the existing backup service or timer.

`archive-sqlite-backup-set EXISTING_SOURCE_DIR NEW_BACKUP_DIR [RESERVE_BYTES]`
creates and verifies the five known SQLite archives and publishes the completed
Linux directory with a durable `.complete` marker. It uses no-clobber publication,
leaves earlier sets alone, and does not change the backup service. The caller
must hold the existing data-sync and leaderboard locks for the complete run; do
not independently run both old and new schedulers or point at a live directory
without those locks. The command keeps one temporary raw snapshot at a time
and reserves 1 GiB by default.

`restore-sqlite-backup-set COMPLETED_BACKUP_DIR NEW_SCRATCH_DIR [RESERVE_BYTES]`
validates gzip and SQLite for all five files, including Arena references, and
publishes a new scratch directory only after every database passes. The old
backup is read-only and an existing destination cannot be replaced. The command
does not switch traffic, copy into a live data directory, or install a job.

Pass `--with-publications` before the source directory to stage a v2
`archive-sqlite-backup-set` that also requires `leaderboards.db`,
`average-publications.db` and `achievement-tempo.db`. These can preserve
the exact last serving results alongside the original five databases. Point
the command at a verified inventory of the real filenames; a missing
publication file fails rather than creating an empty replacement.

The v2 set has a separate `.complete-v2` marker. The updated restore command
recognizes both formats and verifies every archive in the declared format
before the new scratch directory becomes visible. Older tooling must not
treat v2 as a complete five-file set and cannot restore it. Existing v1 sets,
the legacy backup timer and retention rules remain unchanged.

This is opt-in, not scheduled. Run under the existing exclusive worker/backup
locks when later authorized: the individual SQLite snapshots are consistent,
but the operator locks are still needed to freeze a common publication point.
Budget disk for all compressed archives and the largest temporary database
during backup, and the complete uncompressed set plus the reserve on the
verified restore target. Prefer a separate storage target for a near-full host.

This v2 package is bounded to the core application SQLite set plus
publications; it is not an inventory of every persisted file on a host.
Account separately for operational history such as `system-metrics.db`
(verify its independent SQLite archive) and retain the separate Discord
bot's volume and `axis-discord.db` without starting another bot instance.
Inventory any parser checkpoints and reference caches needed for recovery
as well. Do not mix deployment credentials or service configuration into
the SQLite archive set.

For a quiesced Rust site cutover only, use the separate opt-in
`archive-sqlite-backup-set --cutover-inventory EXISTING_DATA NEW_BACKUP_DIR`.
It verifies the five core databases, `leaderboards.db`,
`average-publications.db`, and `system-metrics.db`. The v3 completion
marker records `achievement-tempo.db` as present and verified, or absent
with no archive or restored placeholder. Missing required files, invalid
optional files, or orphaned tempo SQLite journals fail the run rather than
being treated as intentional absence. The source must have no active writers
across the entire set: this is not a cross-database snapshot guarantee.
Restore into a **new scratch directory** using the same Rust generation;
older versions reject the v3 marker. The five-database and strict
`--with-publications` layouts and older markers are unchanged.

This is the app SQLite inventory, not a whole-host backup. Keep the separate
Discord database/volume, feed cursors, queue/parser checkpoints and caches,
and protected signing/provider configuration in the operator's separate
state/secret plan. Treat any additional standalone databases discovered in a
live inventory as out of scope until their snapshot or regeneration is
explicitly verified. In particular, keep the same authorized signing keys and
upstream credentials rather than substituting fixture values.
`write-average-publication EXISTING_SQLITE BATCH_JSON` verifies and commits one
complete calculated average generation for PvP, PvE, Arena, or one Seasonal
cycle. Input carries `scope`, `startedAt`, `generatedAt`, indexed `payloads`
and a required `expectedCurrent` (either the observed generation/time pair
or null for an uninitialized scope). Stale or incomplete batches do not
replace a serving generation. Profile changes during calculation keep the
scope dirty. This does not yet invoke the worker or switch scheduled jobs.

`refresh-average-publication SCOPE SOURCE_SQLITE PUBLICATION_SQLITE RUST_WORKER
[TIMEOUT_MS]` computes and publishes one scope using the existing native cohort
worker. Standard and Arena read players SQLite; Seasonal reads progression
SQLite and requires the configured active cycle. The offline child has a
separate bounded response/time budget and does not share the HTTP computation
queue. A timeout or invalid reply retains the serving generation and records
a brief failure if that generation has not already been superseded.

`materialize-average-due PLAYERS_SQLITE PROGRESSION_SQLITE PUBLICATION_SQLITE
RUST_WORKER` performs one native due pass. It skips fresh scopes, observes the
existing debounce/forced-refresh intervals, and defers with exit code 75
while the Arena profile-sync lease is active. Failed scopes leave the last
publication available and cause a nonzero exit; other due scopes are still
attempted. This does not install or activate a timer.

`publish-pve-achievement-baseline EXISTING_PLAYERS_SQLITE RUST_WORKER` publishes
the PvE display baseline from the existing native worker. It keeps the old
baseline after a worker/transaction failure and handles the legacy JSON1 shapes natively instead of running Node/TypeScript. It does not update the Regular
risk-owner index or change any background job.

`publish-regular-risk-owners EXISTING_PLAYERS_SQLITE` rebuilds the Regular
achievement-owner comparison index in one SQLite transaction. Existing
exclusions, reference total, revision triggers and invalidation semantics are
preserved. This command does not change player data, the display achievement
baseline, or the scheduler.

`publish-regular-achievement-baseline EXISTING_PLAYERS_SQLITE RUST_WORKER`
calculates the Regular display baseline in the native read-only worker, then
publishes it together with the Regular risk-owner index. It refuses to mix
source versions if another connection changed the database during calculation
and retains both current publications if either write fails.

Both baseline commands report whether the native vector calculation or native
SQLite compatibility path was used. Compatibility runs only when the Rust
worker explicitly identifies an unsupported old payload; a missing worker,
protocol failure, or invalid stored JSON does not replace existing data.

`backfill-regular-risk-references EXISTING_PLAYERS_SQLITE EXISTING_PROGRESSION_SQLITE`
repairs legacy Regular risk columns from their exact saved profile version.
The progression file stays read-only; invalid, excluded, superseded or
mismatched rows are not backfilled. Each bounded batch commits separately,
with no upstream fetch or Node/TypeScript fallback.

`materialize-achievement-baselines-due PLAYERS_SQLITE PROGRESSION_SQLITE
RUST_WORKER` performs one native pass: backfill available Regular risk
counters, restore a missing Regular owner index if its display is still
fresh, and rebuild due or invalid Regular/PvE display generations. It
preserves the six-hour interval, continues independent modes after a failure,
and reports a nonzero exit if any requested step failed. No schedule is
installed or activated.

`normalize-pending-progression EXISTING_SQLITE MODE [LIMIT]` walks stale or
missing normalization revisions for Regular/PvE persistent history.
It normalizes each due identity in its own transaction and reports
whether more remain. Other modes/cycles and already-current histories
are not rewritten.

`materialize-progression-due EXISTING_PROGRESSION_SQLITE` performs one native
pass over due Regular/PvE persistent and saved enabled Seasonal cycles. Regular
first finishes pending history normalization; all due scopes refresh aggregate
rows and publish a complete population generation. Legacy achievement IDs and
coercible timestamps use native ICU/numeric handling; malformed rows stay
unknown rather than counting as empty collections. The command expects
an initialized progression schema and respects the existing six-hour cadence.
If another writer has superseded a prepared aggregate generation or a guarded
population promotion does not advance the current pointer, that scope retains
its current population publication and defers with exit 75 unless another scope
failed; unrelated due scopes are still attempted. The command neither
activates cycles nor installs a timer.

`drain-profile-queues EXISTING_PLAYERS EXISTING_PROGRESSION` supervises the four
native profile collectors with one maximum five-hour window, five-minute
slices, failure backoff, and a shared shutdown budget. It uses the running
Rust binary for child processes and emits a structured per-mode report.
`PROFILE_QUEUE_DEADLINE_MS` can set an earlier deadline. An interrupted or
incomplete round has a nonzero exit; the separate legacy-parser refresh is
explicitly not run and no recovery timer is retired. This does not change, or
yet replace, the existing overnight job.

`scan-profile-parser-debt PLAYERS PROGRESSION MODE CYCLE_OR_DASH OPTIONS_OR_DASH LIMIT SCAN_LIMIT`
reads the records still needing the newest parser in Regular, PvE, Arena or an
explicit Seasonal cycle. The optional JSON input carries the legacy
`checkpoint`, known `pveVersions`, and the previous `nextCursor` as `cursor`.
Batches are bounded in scanned identities and selected profiles; an unfinished
scan provides a continuation that does not repeat candidate identities. Unknown
PvE feed versions are reported, not fabricated. Commit a continuation only
after its selected work is handled. This only plans work; it neither updates
profiles from the network nor changes a checkpoint, timer or serving database.

`capture-profile-parser-candidate PLAYERS PROGRESSION MODE CYCLE_OR_DASH AID EXPECTED_VERSION`
fetches one selected profile from the public upstream directly and calls the
existing native storage validators. This never goes through the site's HTTP
routes or Node. A missing profile is distinguished from a stale/retryable
source version (exit 75). Seasonal only admits the configured active capture
cycle. This does not yet pace concurrent/rerun candidates or update a legacy
refresh checkpoint; the nightly schedule is unchanged.

`refresh-profile-parser-debt PLAYERS PROGRESSION CHECKPOINT LOCK` runs the
native parser-refresh pass with the existing version-1 checkpoint, a shared
exclusive lock, and default limits of 100 captures, three minutes and one
request start per second. It fetches the PvE version feed only when legacy
stored rows do not have a known version; live candidates then use the native
writers and checkpoint after each result. A previous incomplete pass can
resume; malformed state is not overwritten. Use the existing checkpoint and
lock paths with the existing outer operator locks. This command does not
replace the nightly launcher, remove a stale foreign lock or change a timer.

`run-native-profile-night PLAYERS PROGRESSION CHECKPOINT LOCK` composes the
native queue collectors and old-parser refresh under the existing
`PROFILE_QUEUE_DEADLINE_MS` five-hour cap. An incomplete collector pass never
advances the parser checkpoint. A clean pass with less than 60 seconds of
useful time remaining reports a short-window skip; otherwise it runs the
native parser refresh. It does not update the systemd units or retire recovery
timers. Run only under the existing outer operator locks when using live data.

`run-native-publications PLAYERS PROGRESSION AVERAGES TEMPO RUST_WORKER`
composes the native daily average, progression and achievement-tempo phases
in their existing order. An ordinary or deferred phase leaves its previous
serving generation intact and does not suppress independent later phases.
The CLI distinguishes deferred work, failure and signal; it has the existing
three-hour window (or an earlier `PUBLICATION_DEADLINE_MS`). It has no Node
fallback and does not change the live launcher, package, routes or timers.

`run-native-publications --without-tempo PLAYERS PROGRESSION AVERAGES RUST_WORKER`
runs averages, then `materialize-achievement-baselines-due`, then progression
within that same window. It explicitly reports omitted achievement
Tempo, even if a tempo path exists in the process environment. Never create
an empty tempo database to make a cutover pass.

`run-native-ranks PLAYERS PROGRESSION LEADERBOARDS` checks the entire explicit
rank policy before starting any child. The Arena ARP identifier and active
Seasonal cycle must already be canonical, and disabling Seasonal ranks must
not mask an enabled invalid Seasonal configuration. It runs only native
children under the supplied deadline. See the separate, opt-in writer
launcher docs; no units, production schedules or existing writers change.

### Portable Community browser widget and optional Rust document

`npm run build:rust-community-client` builds the existing interactive React
widget as one immutable browser module. This is build-time Node only, with
no Next code or legacy contact/payment configuration in the asset. The
manifest in `public/_rust/client/community` records its digest and byte size.

The native /community GET/HEAD is dormant until RUST_COMMUNITY_SSR_ENABLED=true. Keep the existing route and host selection unchanged. When the Seasonal helper or review is active and has its signing configuration, a verified widget manifest is required; otherwise the native document serves the localized coming-soon state with no widget script. The immutable asset is selected by its exact checksum. The page itself is no-store and varies on Cookie and Accept-Language. Run the existing native helper/review APIs before enabling this preview.

### Portable leaderboard browser asset

`node scripts/build-rust-leaderboard-client.mjs` builds the existing React
table and controls with no Next runtime. The asset reads the public dictionary
from the staged Rust document rather than bundling the full old dictionary.
Local filter changes and back/forward navigation preserve the same API queries.
This command does not register a Rust page or change a production build.

### Staging the leaderboard document natively

Build the portable leaderboard client plus the shared Rust UI package. With
`RUST_LEADERBOARD_SSR_ENABLED=true`, Axum validates both manifests before it
starts and emits the localized shell/loading state for `/leaderboard`. This
option requires the native leaderboard API to be enabled. Browsers hydrate
the shared Rust shell and then mount the unchanged table and controls, again
reading the same-origin Rust `/api/leaderboard`. Only the checked immutable
client hash is served. Keep the document, its assets and the API on the same
verified native route when staging; this branch installs no Caddy rules.

The same browser bundle also calls `GET /api/leaderboard/preview` when an
ordinary player card opens. The Rust web role must explicitly select
`RUST_PERSISTENT_LEADERBOARD_PREVIEW_API_ENABLED=true` for PvP and PvE,
`RUST_ARENA_LEADERBOARD_PREVIEW_API_ENABLED=true` for Arena, and
`RUST_SEASONAL_LEADERBOARD_PREVIEW_API_ENABLED=true` for Seasonal. Scope those
settings to the web role, not admission or a night writer. Route the exact
preview URL to that same backend; the table can otherwise work while cards
do not. The native archive's fixture opts in, but the archive does not set
the operator's role configuration. Before any switch, verify both the table
and cards with known saved profiles on the exact candidate release. A JSON
404 `preview_unavailable` for a missing profile is not the same as a plain
404 from an unmounted route, a 503 from a disabled mode or an unavailable
dependency, or a stale publication.

Test the currently served leaderboard generation on a restored database
before selecting this route. If the native API requires a scorer-version
rebuild, prepare and verify that publication before shifting traffic; do
not use a hidden Next fallback. While Next still serves other pages,
navigation into the Rust document must use a document load rather than
assuming Rust answers Next's client-prefetch protocol.

### Portable comparison browser assets

`node scripts/build-rust-compare-client.mjs` emits the existing comparison
widget and its comparison/profile/arena CSS as one hashed asset set. Both files
must be served together. The old Next route retains its original navigation
adapter and the standalone build preserves selections, query replacement,
local history restoration, the configured Seasonal cycle and the same-origin
favorites/profile/cohort APIs. The native comparison document remains off unless RUST_COMPARE_SSR_ENABLED=true.

`tarkov-backend list-admin-accounts QUERY [GENERATED_AT]` reads a bounded page of private analytics accounts from the configured SQLite database for offline parity verification. This command never creates or updates the analytics database; its output is not public.

`GET /api/admin/accounts` reuses the established admin Google subject/session gate and reads analytics, reports and saved moderation state without writing. The URL-safe account cursor and the non-paginated suspicious-source behavior match the existing console.

tarkov-backend read-admin-health-diagnostics QUERY [GENERATED_AT] compares private diagnostic series, status and slow requests with the legacy report. This read-only CLI does not mount a route. Do not expose its output publicly.

POST /api/admin/support-payment performs support-page configuration edits only, and is closed to the owner Google subject with an allowed same-origin JSON request. Crypto glyphs are normalized to software-only lossless WebP, capped at 4 MiB and revision-addressed from their actual bytes. The route has no payment processor or Node dependency.

### Whole-site isolated rehearsal

`ops/Caddyfile.rust-site-staging` is separate from the About pilot and from the
production proxy. It is loopback-only, with explicit ports for the assembled
native site and native profile-admission processes, no Next upstream and no
direct access to the private admission endpoint. Use temporary Caddy state,
scratch databases and a fresh staging-only proxy credential/tag from the
native admission setup. Never reuse a production key or pass real browser
cookies through the probe.

Once the independently reviewed SSR, API and admission changes are assembled,
run `sh scripts/smoke-rust-site-staging.sh PORT FIXTURE_PLAYER_ID`. This checks
the actual ingress for both locales, a seeded saved-profile API, canonical
redirects, hidden AXIS/admin pages, the challenge document, fixed assets and versioned same-origin Rust assets. The probe fetches the referenced asset bytes through the proxy and rejects Next.js markup and HTML masquerading as a script, stylesheet or image.
It is intentionally not green on the About-only pilot. The probe does not run
OCR, publish data, test production restores or alter an installed Caddy file.
Adding this file does not configure or switch any production traffic.

## Standalone profile admission (staging only)

Run `tarkov-backend serve-profile-admission`; it starts no web application,
SQLite store, Next server or profile worker. The default listener is
`127.0.0.1:3119`; `PROFILE_ADMISSION_BIND` selects a private service address
in an isolated proxy network. Do not publish it to the Internet. This mode
does not change any Compose or Caddy configuration.

Set `TURNSTILE_SITE_KEY`, `TURNSTILE_SECRET_KEY`, and the existing 32-byte
hexadecimal `PROFILE_CHALLENGE_SIGNING_KEY` through the private service
environment. Configure `PROFILE_CHALLENGE_HOSTS` only for widget-authorized
site hosts. Also set a distinct 32-byte hexadecimal
`PROFILE_ADMISSION_PROXY_KEY`. The trusted reverse proxy must overwrite
`X-Profile-Proxy-Auth` on both internal Auth and public challenge
upstream requests with the unpadded base64url HMAC-SHA256 of the UTF-8 string
`tarkovstats-profile-admission-proxy-v1` under that proxy key. Keep the tag
private like a bearer token. Do not pass client-supplied values of this
header, the client IP header, or the effective request URI. Deploy proxy
and native service together only after configuration and rollback checks.
This deliberately rejects direct requests that would previously depend
solely on network isolation.

`GET /__health` checks the listener before proxy routing, not widget
availability. The private service preserves the old per-IP and global
admission budgets, distinct HTML and API responses, provider host/action
checks and existing host/IP-bound signed cookie format. Failed verification
does not issue cookies; DNS exceptions, saturation and timeouts treat
crawlers as unverified. Provider redirects are never followed. Deployment
tests use the production-shaped listener with a local synthetic verifier;
they do not call the external website or require a real widget key.

### Optional readiness check for the paired cohort worker

Set `RUST_REQUIRE_COHORT_CONTRACT=true` when rehearsing the assembled native
release. Before binding HTTP, Axum sends a bounded, database-free contract
request to the configured native worker over the ordinary worker protocol.
Missing, old, mismatched and unresponsive worker processes prevent readiness.
Build both binaries from the same reviewed tree and verify their release
asset hashes as well: the probe is protocol compatibility, not a signature
or a substitute for checking the intended Caddy upstream and saved data.

The check is off by default for legacy configurations. This change does
not alter a scheduled job, live proxy, readiness URL or worker result
fallback. There is no separate public contract endpoint.

**Observed nickname history.** The player disclosure reads only our saved data
for the selected AID across PvP, PvE, Arena and publicly admitted Seasonal
cycles. Each mode's current profile remains independent; a name observed in
another mode is not evidence that the first mode changed its current name.
No upstream request is made when it is opened. Existing progression snapshots, the Seasonal modifier observation archive
(where it actually recorded nicknames), and current/previous search indexes
provide historical evidence. Before an index generation is
rotated away, names no longer carried by the current generation are retained
in an additive `nickname_history` table in the same SQLite transaction.
Accepted profile updates preserve the prior nickname as well. The history is
keyed by mode/cycle/AID/name (not a nickname-based player identity); latest
observations determine order. There is no bulk baseline backfill, and a failed
publication does not commit its nickname changes. Only the ten latest distinct
other names appear in the client. The UI does not claim exact change dates or
recover names never observed by either feed or saved snapshots.
