# Tarkov Stats

Tarkov Stats is an open-source web app for exploring public Escape from Tarkov
player statistics. Search for a player, compare profiles, and follow changes in
historical statistics.

## Development

Requires Node.js 22.18 or newer. CI and the production image use Node.js 22.
The native cohort pilot and full test suite also need Rust 1.89+ and a C compiler
for bundled SQLite (CI uses Rust 1.98.1). The web app defaults to TypeScript.

```bash
npm install
npm run dev
```

Open [http://localhost:3000](http://localhost:3000).

The optional [AXIS Discord bot](docs/axis-discord-bot.md) accepts match screenshots
from configured Discord channels without requiring a website account.

Useful checks before opening a pull request:

```bash
npm run i18n:check
npm run lint
npm run typecheck
npm test
npm run build
```

Pull requests run the same checks on Linux before the production image is built.

Most local development works without additional configuration. If a local
integration needs environment variables, copy `.env.example` to `.env` and use
local values only. Never commit `.env` files, credentials, databases, backups,
or deployment configuration.

## Contributing

Bug reports, small fixes, tests, and focused improvements are welcome. Please
open an issue for a larger change before starting implementation, then submit a
pull request with a short description and the checks you ran.

## Project structure

- `app/` — pages and API routes
- `components/` — reusable UI components
- `lib/` — application logic and data access
- `tests/` — automated tests

The application reads public Tarkov data from JSON endpoints and is not
affiliated with Battlestate Games or Tarkov.dev.

## Rust cohort pilot

`npm run rust:build` builds the release executable. Each comparison mode has
its own opt-in switch: `REGULAR_COHORT_BACKEND`, `PVE_COHORT_BACKEND`,
`ARENA_COHORT_BACKEND`, and `SEASONAL_COHORT_BACKEND`. Set a switch to `rust`
to use native computation, or `typescript` (the default) to use the existing
worker. Arena includes both player cohorts and dynamic population averages;
Seasonal includes player cohorts. Two independent compute switches also default
to TypeScript: `SEASONAL_AVERAGE_BACKEND=rust` for dynamic Seasonal averages and
`AVERAGE_METRICS_BACKEND=rust` for the six metric series in Regular, PvE and
Seasonal. These only affect cache misses dispatched by Next; they do not
switch HTTP routing or publication jobs. Jobs share the bounded FIFO and
deadline policy. Calculation failures use the existing API error path.
Only `BASELINE_COHORT_BACKEND=rust` retries on Node when the native worker
reports that the storage schema still needs initialization.

The worker reads the existing `SQLITE_PATH` players database and, for Seasonal,
`PROGRESSION_SQLITE_PATH` / `PROGRESSION_DB_PATH` (default `/data/progression.db`).
Both databases and their current schemas must be initialized through the normal
TypeScript storage path before native activation. Rust is strictly read-only:
it neither creates a missing database nor migrates an old schema. Unlike
TypeScript's first-ever lazy bootstrap, uninitialized Arena/Seasonal storage
reports unavailable through the existing API error path. Failed readiness is
retried on a later job, so external initialization does not require a worker
restart. Normal startup behavior is preserved by the TypeScript defaults.

`RUST_COHORT_BIN` can override the native executable; the production image includes
it and sets the path. Build with the installed host toolchain for local use.

Run `npm run benchmark:rust-cohort -- --mode arena --rows 30000 --iterations 20 --output result.json`
for an isolated synthetic API comparison. `--mode` accepts `regular`, `pve`,
`arena`, or `seasonal`; the benchmark does not access production data.
See [Regular measurement notes](docs/rust-cohort-performance.md) and
[PvE measurement notes](docs/rust-pve-cohort-performance.md) for the earlier local
experiments and their limits. `npm test` builds Rust and runs native/TypeScript
compatibility and regression tests.

For a Linux comparison using the built production image without production data:

```bash
bash scripts/benchmark-rust-container.sh tarkovstats-web:REVISION /tmp/new-benchmark-results
```

This requires a local Linux Docker default context and an output directory that
does not exist. It never pulls images or uses production volumes/credentials.
CI runs the same command, preserves JSON/logs as a 14-day artifact, and writes a
step summary. See [Linux benchmark methodology](docs/rust-linux-cohort-performance.md).
`--backend typescript|rust|both` selects one implementation in the underlying
Node benchmark; the default remains `both`.

## Rust HTTP migration

The target is all application logic in Rust, including the API, background work,
storage ownership and frontend SSR/client behavior. Node.js and Next.js remain
migration dependencies until their application responsibilities are replaced.

The first full HTTP endpoint is `/api/seasonal/cohort`. It has its own Rust
request validation, cycle gate, memory/durable cache, compute admission, response
format, security headers and analytics. The request path does not call a
TypeScript handler or forward business logic to Next. Its compute child is also
Rust, preserving killable deadlines without duplicating the calculation.

The image includes both servers. `SEASONAL_API_UPSTREAM=web:3000` keeps the current
Next route (the default). `web:3001` starts the Rust HTTP server and lets Caddy
route exactly that endpoint directly to it. The existing web memory budget is
retained; port 3001 is internal. Changing this selector requires coordinated
web/Caddy recreation and a compatible rollback image, not just a web image
update. Nothing enables the user-disabled deployment timer.

The Rust HTTP process has its own bounded queue and cache. Legacy Next helpers,
including leaderboard preview, keep their queue during coexistence. Caddy's
32-request bound is per upstream address, so mixed routing can admit 32 requests
to each server. Mixed-load and production readiness must be checked before
activation; worker-only results do not establish that the HTTP migration is
faster. See [HTTP migration, validation and rollout](docs/rust-http-backend.md).

`/api/home/showcase` also has a native Rust handler, including its own showcase
schema initialization and legacy mode migration. Independent
`HOME_SHOWCASE_API_UPSTREAM=web:3000|web:3001` selects Next (default) or Rust.
Either native selector starts the same supervised Rust process; the public
configuration read does not use the cohort/analytics write queue. Activation
requires coordinated web/Caddy recreation and a rollback image labeled
`org.tarkovstats.rust-home-showcase=v1`. See the [home endpoint contract](docs/rust-home-showcase.md).

`ARENA_COHORT_API_UPSTREAM=web:3001` selects native HTTP for the single-player
Arena GET (`/api/average/cohort?mode=arena`). Independently,
`ARENA_BATCH_API_UPSTREAM=web:3001` selects the Arena mode bars
(`/api/average/cohort/batch?mode=arena`). Both default to Next (`web:3000`);
neither changes the UI or other modes. The two Rust routes share the worker
queue and cache; Next shares only durable keys. Change web and Caddy together.
Deploy and rollback images must have the corresponding label for each enabled
route: `org.tarkovstats.rust-arena-cohort-api=v1` or
`org.tarkovstats.rust-arena-batch-api=v1`.

`BASELINE_API_UPSTREAM=web:3001` routes the full `/api/baseline` endpoint
(Regular, PvE, Arena) to Axum and the native cohort worker. It is independent
of the legacy worker-only selector `BASELINE_COHORT_BACKEND`. Next remains
the default (`web:3000`) until a coordinated web/Caddy switch. Verify that
the existing player DB schema is ready and both candidate and rollback images
carry `org.tarkovstats.rust-baseline-api=v1`. The native endpoint does not
initialize the player schema or retry via Node. With no cached answer, missing
storage or worker returns 503; existing stale public data is marked and retried.
The current web container still uses the shared process supervisor.

`PLAYER_RISK_API_UPSTREAM=web:3001` sends all `/api/player/risk` polls to
Axum, without a Next fallback. This only reads existing risk results; keep
the schema, risk writers and initial profile path operational. The selector
defaults to Next (`web:3000`). Change web/Caddy together after checking that
both images support `org.tarkovstats.rust-player-risk-api=v1` and verifying
poll freshness, error rates and latency across all modes under mixed load.

`ARENA_COHORT_API_UPSTREAM=web:3001` opts the single-player Arena cohort GET
(`/api/average/cohort?mode=arena`) into native HTTP without changing the UI or
other modes. It defaults to `web:3000` (Next). The legacy Arena cohort batch
still runs on Next; it and native HTTP share durable keys, not their in-memory
cache or worker queue. Change web and Caddy together and use compatible images
(label `org.tarkovstats.rust-arena-cohort-api=v1`) for both deploy and rollback.

`PLAYER_SEARCH_API_UPSTREAM=web:3000|web:3001` selects the default Next or
opt-in Rust player-search endpoint. See the [player search contract](docs/rust-player-search.md).

The Arena population dashboard now has a Rust SSR/WebAssembly implementation,
including its native `/api/average?mode=arena` data path and shared public shell.
`ARENA_UI_UPSTREAM=web:3000|web:3001` selects the complete route boundary; Next
remains the default. Incoming Next links use document navigation when enabled.
The compatible image must carry `org.tarkovstats.rust-arena-ui=v1` and verified
immutable UI assets. See the [Arena implementation and validation](docs/rust-arena-ui.md)
and the [full UI migration plan](docs/rust-ui-migration.md). Remaining pages,
auth/support/telemetry endpoints and background tasks still require migration;
this first interface does not complete the all-Rust goal.

### Native nickname-index sync

From the same background job/container and under the existing data-sync lock,
`tarkov-backend sync-nickname-index regular|pve|arena [--force] [--dry-run]` downloads
and publishes that mode's player nickname directory without Node. It uses
`SQLITE_PATH` and `PLAYER_INDEX_URL`, `PVE_PLAYER_INDEX_URL` or `ARENA_PLAYER_INDEX_URL` and the
existing SQLite tables. Only the selected index is replaced. The existing
systemd schedule has not switched; do not run both writers concurrently.

Regular and Seasonal use a temporary spool in `SQLITE_TMPDIR` or beside the database.
Allow space for up to 512 MiB of download and the usual SQLite rotation/WAL.
Network I/O finishes before the SQLite writer lock is acquired; an interrupted
or rejected download does not replace the live index.

Use `tarkov-backend sync-nickname-index seasonal [--force] [--dry-run]` for
a collector-ready Seasonal JSON feed (confirmed contract and active collection
window). It uses the initialized progression database (`PROGRESSION_SQLITE_PATH`
or `PROGRESSION_DB_PATH`), not `SQLITE_PATH`. This replaces just the configured
cycle's active index and its previous snapshot; archives and captured profiles
are preserved. This command does not download individual player profiles or
change when collection runs.
