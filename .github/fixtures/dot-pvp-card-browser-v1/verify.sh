#!/usr/bin/env bash
# No deployment, server credentials, published images, system changes or remote runtime.
set -euo pipefail
umask 077
base=a2b014501fea27ac4389bbd23fbdce26fa52c3bf
[[ ${GITHUB_ACTIONS:-} == true && ${GITHUB_REPOSITORY:-} == Namsr/tarkov-stats &&
   ${GITHUB_EVENT_NAME:-} == pull_request && ${GITHUB_RUN_ATTEMPT:-} == 1 &&
   "$(git rev-parse HEAD^)" == "$base" && "$(id -u)" != 0 ]]
root="$PWD"
case "$root" in "${GITHUB_WORKSPACE:?}") ;; *) exit 75 ;; esac
f="$root/.github/fixtures/dot-pvp-card-browser-v1"
stock="$(git diff --no-renames --name-only "$base" HEAD | LC_ALL=C sort)"
wanted="$(printf '%s\n'  .github/fixtures/dot-pvp-card-browser-v1/browser.py  .github/fixtures/dot-pvp-card-browser-v1/fixture.mjs  .github/fixtures/dot-pvp-card-browser-v1/fix.patch  .github/fixtures/dot-pvp-card-browser-v1/verify.sh  .github/workflows/dot-pvp-card-browser-v1.yml | LC_ALL=C sort)"
[[ "$stock" == "$wanted" ]]
echo "7279998cfb6f12671d2aa566c923e85d426fa6546c9a5796a2a37218a8924e46  $f/fix.patch" | sha256sum --check
git apply --check "$f/fix.patch"
git apply "$f/fix.patch"
expected_pins=$'317dfd221fc96b11923c5584c93167970d1d5b05\n5984281a8c50887259e3019465afe9e6eef54383\n64afd42ecdf3cb35cddff7062345064cad996185\nf67180c5da6879472ff714617788e0b360b2f931\n3d2b2a102c7717d12cd9b8953b15dcdc9a1f2a5a'
[[ "$(git hash-object components/LeaderboardPreview.tsx lib/i18n/messages.json types/leaderboard-preview.ts \
 rust/backend/src/leaderboard/preview.rs rust/backend/src/leaderboard/preview/persistent.rs)" == "$expected_pins" ]]
temp="$(mktemp -d "${RUNNER_TEMP:?}/pvp-card-proof.XXXXXXXX")"
trap 'rm -rf -- "$temp"' EXIT
mkdir "$temp/home" "$temp/runtime" "$temp/tmp"
chrome=/opt/google/chrome/google-chrome
driver=/usr/local/share/chromedriver-linux64/chromedriver
test -x "$chrome" && test -x "$driver"
node="$(command -v node)"
python=/usr/bin/python3
# The browser and app test children see no CI credentials or production environment.
safe_env=(env -i "HOME=$temp/home" "TMPDIR=$temp/tmp" "XDG_RUNTIME_DIR=$temp/runtime" "PATH=/usr/bin:/bin" "TEST_CHROME=$chrome" "TEST_CHROMEDRIVER=$driver" "TEST_PYTHON=$python")
timeout 36s "${safe_env[@]}" "$python" -I "$f/browser.py" --sandbox-only

rustup toolchain install 1.98.1 --profile minimal --target wasm32-unknown-unknown
export RUSTUP_TOOLCHAIN=1.98.1
npm ci --ignore-scripts --no-audit --no-fund
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
 --connect-timeout 10 --max-time 90 --output "$temp/wasm-bindgen.tgz" \
 https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.129/wasm-bindgen-0.2.129-x86_64-unknown-linux-musl.tar.gz
echo "82d12bb940e2d4e72e0d5605387fc1b8ca179044e012b620f0ce4e7440e8320e  $temp/wasm-bindgen.tgz" | sha256sum --check
tar -xOf "$temp/wasm-bindgen.tgz" wasm-bindgen-0.2.129-x86_64-unknown-linux-musl/wasm-bindgen >"$temp/wasm-bindgen"
chmod 0500 "$temp/wasm-bindgen"
test "$("$temp/wasm-bindgen" --version)" = "wasm-bindgen 0.2.129"
WASM_BINDGEN_BIN="$temp/wasm-bindgen" node scripts/build-rust-ui.mjs
node scripts/build-rust-leaderboard-client.mjs "$temp/leaderboard-ui"
CARGO_PROFILE_DEV_DEBUG=0 CARGO_TARGET_DIR="$temp/native" cargo build --locked --manifest-path rust/backend/Cargo.toml --bin tarkov-backend
CARGO_PROFILE_DEV_DEBUG=0 CARGO_TARGET_DIR="$temp/native" cargo build --locked --manifest-path rust/cohort-worker/Cargo.toml --bin tarkov-cohort-worker
"$node" scripts/i18n-check.mjs
timeout 96s "${safe_env[@]}" \
 RUST_BACKEND_BIN="$temp/native/debug/tarkov-backend" RUST_COHORT_BIN="$temp/native/debug/tarkov-cohort-worker" \
 TEST_ARENA_UI="$root/public/_rust/arena" TEST_LEADERBOARD_UI="$temp/leaderboard-ui" \
 "$node" --test "$f/fixture.mjs"
