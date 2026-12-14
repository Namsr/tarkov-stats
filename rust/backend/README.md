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

For a local two-process rehearsal, start the Rust backend with
`RUST_API_BIND=127.0.0.1:38081`, the About selector and the synthetic
`RUST_ABOUT_CONTACT_ADDRESS=help@example.invalid`, then run
`caddy run --config ops/Caddyfile.rust-staging --adapter caddyfile` from the
repository root. Run `sh scripts/smoke-rust-staging.sh` to validate actual
proxied HTML and all three hashed resources. The listener is loopback-only;
no production host, reverse proxy, timer or deployment mechanism is changed.
Other routes intentionally return 404 rather than falling back to Next, and
profile traffic must not be added without its admission guard.
