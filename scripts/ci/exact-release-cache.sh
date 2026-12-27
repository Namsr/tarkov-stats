#!/usr/bin/env bash
# Exact-source retry cache. Never recover a compiled workspace from another tree.
# Cargo still runs its original --release --locked build on every CI invocation.
set -euo pipefail
[[ $GITHUB_ACTIONS == true && $(uname -s) == Linux && $GITHUB_SHA =~ ^[0-9a-f]{40}$ ]]
[[ $(git rev-parse HEAD) == "$GITHUB_SHA" ]]
git diff --quiet
git diff --cached --quiet
mode=$1 profile=$2
case "$profile" in backend|ocr) ;; *) exit 2;; esac
tree=$(git rev-parse 'HEAD^{tree}')
# Include only compiler and image identity, never credentials or unrelated environment variables.
environment=$(
  {
    rustc -Vv
    cargo -V
    uname -sm
    printf '%s\n' "${ImageOS:-}" "${ImageVersion:-}"
    cc --version
    ld --version
    printf '%s\n' "${RUSTFLAGS:-}" "${CARGO_ENCODED_RUSTFLAGS:-}" "${CARGO_INCREMENTAL:-}" "${CARGO_PROFILE_RELEASE_LTO:-}" "${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-}" "${CARGO_PROFILE_RELEASE_OPT_LEVEL:-}" "${CARGO_TARGET_DIR:-}" "${CC:-}" "${CXX:-}" "${CFLAGS:-}" "${CXXFLAGS:-}"
  } | sha256sum | cut -d' ' -f1
)
key=ci-exact-release-v1-$profile-$environment-$tree
marker=rust/backend/target/ci-release-cache
binary=rust/backend/target/release/tarkov-backend
case "$mode" in
  key)
    echo "key=$key" >> "$GITHUB_OUTPUT"
    ;;
  restore)
    [[ ${EXACT_KEY:-} == "$key" && -f $marker.key && ! -L $marker.key && $(cat "$marker.key") == "$key" ]]
    [[ -x $binary && -f $marker.sha256 && ! -L $marker.sha256 ]]
    # Only an exact tree can be restored. Do not mask changed sources by setting
    # their timestamps back. Source identity is verified by Git, not mtime.
    [[ $(cat "$marker.sha256") =~ ^[a-f0-9]{64}$ ]]
    [[ $(sha256sum "$binary" | cut -d' ' -f1) == "$(cat "$marker.sha256")" ]]
    git ls-files -z | xargs -0 touch -h -c -d '2000-01-01 UTC' --
    git diff --quiet
    git diff --cached --quiet
    ;;
  seal)
    [[ ${EXACT_KEY:-} == "$key" && -x $binary ]]
    printf '%s\n' "$key" > "$marker.key"
    sha256sum "$binary" | cut -d' ' -f1 > "$marker.sha256"
    ;;
  *) exit 2;;
esac
