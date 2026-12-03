# Rust player search API

`PLAYER_SEARCH_API_UPSTREAM` selects `/api/player/search` independently from the
other API and UI selectors. `web:3000` is the default and uses the existing
Next handler; `web:3001` opts into the Rust handler. A routing change requires
coordinated web and Caddy recreation. The deploy guard requires both the
candidate and rollback image to advertise `org.tarkovstats.rust-player-search=v1`
when the native selector is active. A refused connection retries the selected
upstream, without changing backends.

The endpoint reads the persistent and Seasonal nickname directories through
a dedicated bounded read-only worker, with the existing TS busy timeouts of
5 seconds and 30 seconds per SQLite operation respectively, and preserves the Seasonal rollout gate. A queued request is skipped if its receiver has closed, but a SQLite operation already in progress still runs until it completes or its busy timeout expires; multiple operations can each wait. Normal request
analytics retain their existing write behaviour. The Rust grouping uses ICU4X
collation for saved names. The current VPS Node 22 image uses en-US with an
unset locale, C, or POSIX. The Rust reader uses the same fallback and a test
compares its ordering of synthetic names against that Node image's observed order.
Verify locale and ICU behavior again if the deployment environment changes.
The real-handler differential test is `tests/rust-player-search-http.test.mjs`;
run it with the freshly built backend and cohort worker as in the other Rust
HTTP tests. Production activation requires a separately reviewed rollout.

The shared native analytics writer creates and extends the request-event table
and records search identities. It does not run the Next-owned audience backfill
or retention cleanup, and it refuses an existing non-DELETE journal rather
than changing its mode. The complete analytics owner remains on Next; removal
of that owner requires a separately reviewed migration.
