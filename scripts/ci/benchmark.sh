#!/usr/bin/env bash
set -euo pipefail
suite=$1 output=$2
[[ $GITHUB_ACTIONS == true && $(uname -s) == Linux && $RUNTIME_DIGEST =~ ^sha256:[a-f0-9]{64}$ ]]
[[ ! -e $output && ! -L $output ]]
mkdir "$output"
runtime="$RUNNER_TEMP/comparison"
test "$(cat "$runtime/REVISION")" = "$GITHUB_SHA"
backends=(typescript rust)
case "$suite" in
  arena)
    build="$output/arena-build"
    mkdir -p "$build/.next"
    cp -a "$runtime"/{scripts,lib,types} "$build/"
    mv "$runtime" "$build/.next/standalone"
    runtime="$build/.next/standalone"
    export NEXT_STANDALONE_ENTRY="$runtime/server.js"
    export RUST_BACKEND_BIN="$runtime/rust/backend/target/release/tarkov-backend"
    export RUST_COHORT_BIN="$runtime/rust/cohort-worker/target/release/tarkov-cohort-worker"
    export RUST_UI_ASSETS="$runtime/public/_rust/arena"
    export ARENA_BENCH_IMAGE=runtime.tar.zst ARENA_BENCH_IMAGE_ID="$RUNTIME_DIGEST"
    export ARENA_BENCH_IMAGE_NODE="$(node --version)" ARENA_BROWSER_OUTPUT="$output/evidence"
    printf '{"runtimeDigest":"%s","sourceRevision":"%s","execution":"native"}\n' \
      "$RUNTIME_DIGEST" "$GITHUB_SHA" > "$output/image-provenance.json"
    exec timeout --signal=TERM --kill-after=120s 300s node scripts/benchmark-rust-arena-browser.mjs ;;
  cohort) modes=(regular pve arena seasonal); script=cohort; summary=container ;;
  http) modes=(http); script=http; summary=http; backends=(typescript next-rust rust) ;;
  persistent) modes=(persistent); script=persistent-http; summary=persistent-http ;;
  *) exit 2 ;;
esac

# PRs check correctness at both concurrency levels. Only full runs measure latency.
rows=30000 iterations=20
if [[ ${GITHUB_EVENT_NAME:-} == pull_request ]]; then
  rows=5000 iterations=4
fi
rounds=(1 2)
part=${3:-}
if [[ -n "$part" ]]; then
  if [[ $suite == cohort ]]; then
    case "$part" in regular|pve|arena|seasonal) modes=("$part");; *) exit 2;; esac
  else
    case "$part" in 1|2) rounds=("$part");; *) exit 2;; esac
  fi
fi
for mode in "${modes[@]}"; do
  for round in "${rounds[@]}"; do
    args=(--repetition "$round")
    if [[ $suite == cohort ]]; then args=(--mode "$mode"); fi
    for ((i=0;i<${#backends[@]};i++)); do
      index=$i
      if ((round == 2)); then index=$((${#backends[@]}-1-i)); fi
      backend=${backends[index]}
      stem="$output/$mode-round$round-$backend"
      echo "Starting $mode round $round ($backend)"
      if ! bash scripts/ci/isolated.sh "$runtime" "$suite" "$(command -v node)" \
        --experimental-strip-types --experimental-sqlite --import ./scripts/inspect.mjs \
        "scripts/benchmark-rust-$script.mjs" --backend "$backend" --rows "$rows" --iterations "$iterations" \
        "${args[@]}" > "$stem.json" 2> "$stem.log"; then
        tail -n 40 "$stem.log" >&2
        exit 1
      fi
      sed -n 's/^NATIVE_EVIDENCE //p' "$stem.log" > "$stem.inspect.json"
      test -s "$stem.inspect.json"
    done
  done
done
if [[ -z "$part" ]]; then node "scripts/summarize-rust-$summary-benchmark.mjs" "$output"; fi
