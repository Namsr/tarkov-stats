#!/usr/bin/env bash
set -euo pipefail
shopt -s nullglob
suite=$1 inputs=$2 output=$3
[[ $GITHUB_ACTIONS == true && $(uname -s) == Linux && $RUNTIME_DIGEST =~ ^sha256:[a-f0-9]{64}$ ]]
[[ ! -e $output && ! -L $output ]]
mkdir "$output"
prefix=bench-shard-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT-$suite-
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
    node -e 'const p=require(process.argv[1]); if (p.runtimeDigest!==process.env.RUNTIME_DIGEST||p.sourceRevision!==process.env.GITHUB_SHA||p.execution!=="native") process.exit(1)' "$dir/image-provenance.json"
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
  node "scripts/summarize-rust-$summary-benchmark.mjs" "$output"
fi
