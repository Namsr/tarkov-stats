#!/usr/bin/env bash
# Same accepted archive builder and dependencies as rust-site-archive.yml.
set -euo pipefail
: "${RUNNER_TEMP:?}"
[[ $# == 1 ]]
native=$1
[[ $(realpath -e -- "$native") == "$native" ]]
cd -- "$native"
test "$(git rev-parse HEAD HEAD^{tree})" = $'3b64cf6b6d19cde9abbda4fb341975c5c7c7d4b9\n9dba07222b23fff8a54dc3220a2274be3c9d744f'
test "$(node --version)" = v24.24.0
test ! -e public/_rust
test ! -e "$RUNNER_TEMP/seasonal-native"
unset GH_TOKEN GITHUB_TOKEN
rustup toolchain install 1.98.1 --profile minimal --target wasm32-unknown-unknown
rustup default 1.98.1
curl -fsSL --retry 3 --max-time 90 -o "$RUNNER_TEMP/seasonal-bindgen.tgz" \
  https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.129/wasm-bindgen-0.2.129-x86_64-unknown-linux-musl.tar.gz
printf '%s  %s\n' 82d12bb940e2d4e72e0d5605387fc1b8ca179044e012b620f0ce4e7440e8320e "$RUNNER_TEMP/seasonal-bindgen.tgz" | sha256sum -c -
tar -xzf "$RUNNER_TEMP/seasonal-bindgen.tgz" -C "$RUNNER_TEMP" --strip-components=1 \
  wasm-bindgen-0.2.129-x86_64-unknown-linux-musl/wasm-bindgen
test "$("$RUNNER_TEMP/wasm-bindgen" --version)" = "wasm-bindgen 0.2.129"
export WASM_BINDGEN_BIN="$RUNNER_TEMP/wasm-bindgen"
curl -fsSL --retry 3 --max-time 120 -o "$RUNNER_TEMP/seasonal-onnx.whl" \
  https://files.pythonhosted.org/packages/34/35/e7f862dbacbc99fadd9b14a614e49c99bf0f35fd9927a82f096e3de33531/onnxruntime-1.30.0-cp312-cp312-manylinux_2_28_x86_64.whl
printf '%s  %s\n' fa688e7891a6aa206636fe7372e27ee75fd17713289f6b4fc7b190e0a7de9328 "$RUNNER_TEMP/seasonal-onnx.whl" | sha256sum -c -
npm ci --ignore-scripts --no-audit --no-fund
cargo build --release --locked --manifest-path rust/backend/Cargo.toml \
  --features axis-ocr-onnx,axis-ocr-vips --bin tarkov-backend
cargo build --release --locked --manifest-path rust/cohort-worker/Cargo.toml \
  --bin tarkov-cohort-worker --bin tarkov-leaderboard
npm run rust:ui:build
for page in account admin community compare home leaderboard player population support; do
  node "scripts/build-rust-$page-client.mjs"
done
python3 -I scripts/package-rust-site.py "$RUNNER_TEMP/seasonal-onnx.whl" "$RUNNER_TEMP/seasonal-native"
