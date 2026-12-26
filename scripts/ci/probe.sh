#!/usr/bin/env bash
set -euo pipefail
export PORT=3000 HOSTNAME=127.0.0.1 RUST_API_BIND=127.0.0.1:3001
export WEB_BACKGROUND_WORKERS=false SEASONAL_ENABLED=false AVERAGE_PUBLICATIONS_ENABLED=false
export RUST_COHORT_BIN=/app/rust/cohort-worker/target/release/tarkov-cohort-worker
export RUST_API_BIN=/app/rust/backend/target/release/tarkov-backend
export SQLITE_PATH=/data/players.db BANS_SQLITE_PATH=/data/bans.db PROGRESSION_SQLITE_PATH=/data/progression.db
export ADMIN_ANALYTICS_SQLITE_PATH=/data/admin-analytics.db AVERAGE_PUBLICATION_SQLITE_PATH=/data/average-publications.db
export LEADERBOARD_SQLITE_PATH=/data/leaderboards.db
case "$1" in
  api)
    "$RUST_COHORT_BIN" </dev/null
    python3 - <<'PY'
import sqlite3
with sqlite3.connect("/data/players.db") as db:
    db.executescript("""
      CREATE TABLE players(aid INTEGER PRIMARY KEY, pmc_survival_rate REAL,
        pmc_kd_ratio REAL, pmc_kills_per_raid REAL, longest_win_streak INTEGER);
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      INSERT INTO players VALUES (1, 50, 2, 1, 3), (2, 60, 9, 2, 5);
      INSERT INTO excluded_players VALUES (2);
    """)
PY
    export ARENA_BATCH_API_UPSTREAM=web:3001 BASELINE_API_UPSTREAM=web:3001 PLAYER_RISK_API_UPSTREAM=web:3001
    # The Rust worker launcher needs nice. Keep Node out of the API search path.
    tools=$(mktemp -d)
    ln -s /usr/bin/nice "$tools/nice"
    PATH="$tools" "$RUST_API_BIN" &
    pid=$!
    trap 'kill "$pid"' EXIT
    base=http://127.0.0.1:3001
    curl -fsS --retry 8 --retry-connrefused --retry-delay 1 "$base/healthz" | grep -q '"service":"rust-api"'
    for route in baseline player/risk average/cohort/batch player/search; do
      test "$(curl -sS -X OPTIONS -o /dev/null -w '%{http_code}' "$base/api/$route")" = 204
    done
    curl -fsS "$base/api/baseline?mode=regular" | python3 -c '
import json, sys
data = json.load(sys.stdin)
assert data["n"] == 1 and data["metrics"]["pmc_kd_ratio"]["mean"] == 2, data'
    ;;
  web)
    node scripts/start-web.mjs &
    pid=$!
    trap 'kill "$pid"' EXIT
    curl -fsS --retry 20 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/healthz >/dev/null
    group=$(sed -n 's/^0:://p' /proc/self/cgroup)
    test -n "$group"
    while read -r child; do
      if grep -aEq 'scripts/(materialize-|sync-axis-league)' "/proc/$child/cmdline"; then
        echo "HTTP-only service launched a background worker" >&2
        exit 1
      fi
    done < "/sys/fs/cgroup$group/cgroup.procs"
    ;;
  workers)
    export AVERAGE_MATERIALIZE_ONCE=true PROGRESSION_MATERIALIZE_ONCE=true
    unset AVERAGE_PUBLICATIONS_ENABLED
    nice -n 19 node --experimental-strip-types --experimental-sqlite --experimental-loader ./scripts/ts-alias-loader.mjs scripts/materialize-average-publications.mjs
    nice -n 19 node --experimental-strip-types --experimental-sqlite scripts/materialize-progression-population.mjs
    nice -n 19 node --experimental-strip-types --experimental-sqlite scripts/materialize-achievement-tempo.mjs
    ;;
  http)
    export SEASONAL_API_UPSTREAM=web:3001 HOME_COVERAGE_API_UPSTREAM=web:3001 PROGRESSION_TIMELINE_API_UPSTREAM=web:3001
    node scripts/start-web.mjs &
    pid=$!
    trap 'kill "$pid"' EXIT
    node scripts/verify-rust-http-runtime.mjs
    ;;
  arena)
    export SEASONAL_API_UPSTREAM=web:3000 HOME_SHOWCASE_API_UPSTREAM=web:3000 ARENA_UI_UPSTREAM=web:3001
    export RUST_UI_RUNTIME_FIXTURE=true SQLITE_PATH=/data/rust-arena-runtime-smoke.db
    export AVERAGE_PUBLICATION_SQLITE_PATH=/data/rust-arena-runtime-cache.db
    "$RUST_API_BIN" &
    pid=$!
    trap 'kill "$pid"' EXIT
    node --experimental-strip-types --experimental-sqlite scripts/verify-rust-http-runtime.mjs --arena-ui
    ;;
  *) exit 2 ;;
esac
