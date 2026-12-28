#!/usr/bin/env bash
set -euo pipefail
shopt -s nullglob
suite=$1 inputs=$2 output=$3
[[ $GITHUB_ACTIONS == true && $(uname -s) == Linux && $RUNTIME_DIGEST =~ ^sha256:[a-f0-9]{64}$ ]]
[[ ! -e $output && ! -L $output ]]
mkdir "$output"
prefix=bench-shard-$GITHUB_RUN_ID-${RUNTIME_DIGEST#sha256:}-$suite-
case "$suite" in
  cohort) parts=(regular pve arena seasonal); backends=(typescript rust); summary=container;;
  persistent) parts=(1 2); backends=(typescript rust); summary=persistent-http;;
  http) parts=(1 2); backends=(typescript next-rust rust); summary=http;;
  arena) parts=(all);;
  *) exit 2;;
esac
dirs=("$inputs"/*)
[[ ${#dirs[@]} -eq ${#parts[@]} ]]
for part in "${parts[@]}"; do
  dir="$inputs/$prefix$part"
  [[ -d $dir && ! -L $dir ]]
  if [[ $suite == arena ]]; then
    [[ -s $dir/image-provenance.json && -d $dir/evidence ]]
    for evidence in raw.json summary.md next.png rust.png; do
      [[ -s $dir/evidence/$evidence && ! -L $dir/evidence/$evidence ]]
    done
    node - "$dir" <<'NODE'
const assert = require("node:assert/strict");
const {readFileSync} = require("node:fs");
const root = process.argv[2];
const p = JSON.parse(readFileSync(root + "/image-provenance.json"));
assert.equal(p.runtimeDigest, process.env.RUNTIME_DIGEST);
assert.equal(p.sourceRevision, process.env.GITHUB_SHA);
assert.equal(p.execution, "native");
const r = JSON.parse(readFileSync(root + "/evidence/raw.json"));
assert.equal(r.failure, null);
assert.equal(r.samples.length, process.env.GITHUB_EVENT_NAME === "pull_request" ? 8 : 20);
assert.equal(r.functional.length, 2);
assert.equal(r.warmups.length, 2);
assert.equal(r.versions.imageId, process.env.RUNTIME_DIGEST);
assert.equal(r.versions.head, process.env.GITHUB_SHA);
NODE
    cp -a "$dir/image-provenance.json" "$dir/evidence" "$output/"
    continue
  fi
  if [[ $suite == cohort ]]; then
    mode=$part
    rounds=(1 2)
  else
    mode=$suite
    rounds=("$part")
  fi
  files=("$dir"/*)
  [[ ${#files[@]} -eq $((${#backends[@]} * ${#rounds[@]} * 3)) ]]
  for round in "${rounds[@]}"; do
    for backend in "${backends[@]}"; do
      for suffix in json log inspect.json; do
        name=$mode-round$round-$backend.$suffix
        [[ -f $dir/$name && ! -L $dir/$name && ! -e $output/$name ]]
        cp "$dir/$name" "$output/$name"
      done
    done
  done
done
if [[ $suite != arena ]]; then
  node - "$suite" "$output" <<'NODE'
const assert = require("node:assert/strict");
const {readFileSync,readdirSync} = require("node:fs");
const [suite,root] = process.argv.slice(2);
const parity = process.env.GITHUB_EVENT_NAME === "pull_request";
const pairs = new Map();
for (const name of readdirSync(root).filter(v => v.endsWith(".json") && !v.endsWith(".inspect.json"))) {
  const r = JSON.parse(readFileSync(root + "/" + name));
  assert.equal(suite === "persistent" ? r.rows : r.fixture.peerAccounts, parity ? 5000 : 30000);
  assert.equal(suite === "persistent" ? r.iterations : r.methodology.iterations, parity ? 4 : 20);
  const pair = name.replace(/-(typescript|next-rust|rust)\.json$/, "");
  assert.equal(typeof r.environment.cpu, "string");
  const environment = [r.environment.cpu, r.environment.node, r.environment.release];
  if (pairs.has(pair)) assert.deepEqual(pairs.get(pair), environment, "benchmark pair must share its runner");
  else pairs.set(pair, environment);
}
NODE
  node "scripts/summarize-rust-$summary-benchmark.mjs" "$output"
  if [[ ${GITHUB_EVENT_NAME:-} == pull_request ]]; then
    sed -i '1i> PR correctness check only. Do not use these samples for performance comparisons.\n' "$output/summary.md"
  fi
fi
