#!/usr/bin/env bash
# Next is the comparison baseline. This directory is never a deployment artifact.
set -euo pipefail
export NEXT_TELEMETRY_DISABLED=1
npm run build
root="$RUNNER_TEMP/comparison"
mkdir "$root"
cp -a .next/standalone/. "$root/"
mkdir -p "$root/.next/cache" "$root/scripts" "$root/tests/fixtures"
cp -a .next/static "$root/.next/"
cp -a public lib types "$root/"
cp scripts/*.mjs "$root/scripts/"
cp tests/fixtures/{rust-cohort-data,rust-arena-seasonal-data,rust-population-data,next-cache-shim,next-server-entry}.mjs "$root/tests/fixtures/"
cp --parents app/api/{average,seasonal}/cohort/route.ts "$root/"
cp --parents rust/backend/target/release/tarkov-backend rust/cohort-worker/target/release/{tarkov-cohort-worker,tarkov-leaderboard} rust/leaderboard-wasm/target/wasm32-unknown-unknown/release/tarkov_leaderboard_wasm.wasm "$root/"
cp scripts/ci/{probe.sh,inspect.mjs,native-evidence.mjs} "$root/scripts/"
git rev-parse HEAD > "$root/REVISION"
test "$(cat "$root/REVISION")" = "$GITHUB_SHA"
chmod -R a+rX "$root"
