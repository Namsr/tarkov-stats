#!/usr/bin/env bash
# Next is the comparison baseline. This directory is never a deployment artifact.
set -euo pipefail
export NEXT_TELEMETRY_DISABLED=1
root="$RUNNER_TEMP/comparison"
prepare() {
  npm run build
  mkdir "$root"
  cp -a .next/standalone/. "$root/"
  mkdir -p "$root/.next/cache" "$root/scripts" "$root/tests/fixtures"
  cp -a .next/static "$root/.next/"
  cp -a public lib types "$root/"
  cp scripts/*.mjs "$root/scripts/"
  cp tests/fixtures/{rust-cohort-data,rust-arena-seasonal-data,rust-population-data,next-cache-shim,next-server-entry}.mjs "$root/tests/fixtures/"
  cp --parents app/api/{average,seasonal}/cohort/route.ts "$root/"
  cp scripts/ci/{probe.sh,inspect.mjs,native-evidence.mjs} "$root/scripts/"
  git rev-parse HEAD > "$root/REVISION"
  test "$(cat "$root/REVISION")" = "$GITHUB_SHA"
}
attach() {
  test "$(cat "$root/REVISION")" = "$GITHUB_SHA"
  cp --parents rust/backend/target/release/tarkov-backend rust/cohort-worker/target/release/{tarkov-cohort-worker,tarkov-leaderboard} rust/leaderboard-wasm/target/wasm32-unknown-unknown/release/tarkov_leaderboard_wasm.wasm "$root/"
  # The independently built Arena assets were present in public before the old Next build.
  # They are static files, not compilation inputs, and must be staged before smoke tests.
  mkdir -p "$root/public/_rust"
  if [[ ! -e $root/public/_rust/arena ]]; then cp -a public/_rust/arena "$root/public/_rust/"; fi
  cmp "$root/public/_rust/arena/manifest.json" public/_rust/arena/manifest.json
  # The Next file tracer used to absorb CI transport files and the 1.5 GiB
  # debug executable. Neither is used by this release comparison runtime.
  if [[ ${1:-strict} == strict ]]; then
    for extra in native.tar backend_release.tar worker_release.tar ui.tar ui_contract.tar rust/backend/target/debug/tarkov-backend rust/axis-probability/target/debug/axis-probability; do
      test ! -e "$root/$extra"
    done
  fi
  chmod -R a+rX "$root"
}
case "${1:-all}" in
  all) prepare; attach legacy;;
  prepare) test ! -e public/_rust; prepare;;
  attach) test ! -e "$root/public/_rust/arena"; attach;;
  *) exit 2;;
esac
