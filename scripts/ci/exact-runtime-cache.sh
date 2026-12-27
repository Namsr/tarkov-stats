#!/usr/bin/env bash
# A comparison runtime can be reused ONLY for an identical full source tree.
# Build, lint, test, packaging and benchmark checks still run in the current CI.
set -euo pipefail
[[ $GITHUB_ACTIONS == true && $(uname -s) == Linux && $GITHUB_SHA =~ ^[0-9a-f]{40}$ ]]
[[ $(git rev-parse HEAD) == "$GITHUB_SHA" ]]
git diff --quiet
git diff --cached --quiet
tree=$(git rev-parse 'HEAD^{tree}')
envhash=$({ node --version; uname -sm; cat /etc/os-release; printf '%s\n' "${ImageOS:-}" "${ImageVersion:-}" "rust:1.98.1"; } | sha256sum | cut -d' ' -f1)
key=ci-exact-runtime-v1-$envhash-$tree
cache=.ci-runtime-cache
root="$RUNNER_TEMP/comparison"
case "$1" in
  key) echo "key=$key" >> "$GITHUB_OUTPUT";;
  restore)
    [[ ${EXACT_KEY:-} == "$key" && $(cat "$cache/key") == "$key" && $(cat "$cache/tree") == "$tree" ]]
    [[ $(cat "$cache/digest") =~ ^[a-f0-9]{64}$ && $(cat "$cache/built") =~ ^[a-f0-9]{40}$ ]]
    [[ $(sha256sum "$cache/runtime.tar.zst" | cut -d' ' -f1) == "$(cat "$cache/digest")" ]]
    [[ ! -e $root ]]
    mkdir "$root"
    tar -I zstd -xf "$cache/runtime.tar.zst" -C "$root"
    [[ $(cat "$root/SOURCE_TREE") == "$tree" && $(cat "$root/BUILT_REVISION") == "$(cat "$cache/built")" ]]
    [[ $(cat "$root/REVISION") == "$(cat "$cache/built")" ]]
    printf '%s\n' "$GITHUB_SHA" > "$root/REVISION"
    echo "Exact-tree cache reused: compiled revision $(cat "$root/BUILT_REVISION"), current revision $GITHUB_SHA, identical tree $tree"
    ;;
  identify)
    printf '%s\n' "$tree" > "$root/SOURCE_TREE"
    printf '%s\n' "$GITHUB_SHA" > "$root/BUILT_REVISION"
    ;;
  seal)
    if [[ ${EXACT_KEY:-} != "$key" ]]; then
      echo "Runner image or tool version changed; do not save reusable runtime"
      echo "save=false" >> "$GITHUB_OUTPUT"
      exit 0
    fi
    [[ $(cat "$root/SOURCE_TREE") == "$tree" && $(cat "$root/BUILT_REVISION") == "$GITHUB_SHA" && $(cat "$root/REVISION") == "$GITHUB_SHA" ]]
    mkdir "$cache"
    cp "$RUNNER_TEMP/runtime.tar.zst" "$cache/runtime.tar.zst"
    sha256sum "$cache/runtime.tar.zst" | cut -d' ' -f1 > "$cache/digest"
    printf '%s\n' "$key" > "$cache/key"
    printf '%s\n' "$tree" > "$cache/tree"
    printf '%s\n' "$GITHUB_SHA" > "$cache/built"
    echo "save=true" >> "$GITHUB_OUTPUT"
    ;;
  *) exit 2;;
esac
