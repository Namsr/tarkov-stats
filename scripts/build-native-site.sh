#!/usr/bin/env bash
set -euo pipefail
rustup toolchain install 1.98.1 --profile minimal --target wasm32-unknown-unknown
rustup default 1.98.1
curl -fsSL --retry 3 --max-time 90 -o "$RUNNER_TEMP/bindgen.tgz" \
  https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.129/wasm-bindgen-0.2.129-x86_64-unknown-linux-musl.tar.gz
echo "82d12bb940e2d4e72e0d5605387fc1b8ca179044e012b620f0ce4e7440e8320e  $RUNNER_TEMP/bindgen.tgz" | sha256sum -c -
tar -xzf "$RUNNER_TEMP/bindgen.tgz" -C "$RUNNER_TEMP" --strip-components=1 \
  wasm-bindgen-0.2.129-x86_64-unknown-linux-musl/wasm-bindgen
test "$("$RUNNER_TEMP/wasm-bindgen" --version)" = "wasm-bindgen 0.2.129"
export WASM_BINDGEN_BIN="$RUNNER_TEMP/wasm-bindgen"
# package-rust-site.py verifies the pinned wheel before extraction.
curl -fsSL --retry 3 --max-time 120 -o "$RUNNER_TEMP/onnx.whl" \
  https://files.pythonhosted.org/packages/34/35/e7f862dbacbc99fadd9b14a614e49c99bf0f35fd9927a82f096e3de33531/onnxruntime-1.30.0-cp312-cp312-manylinux_2_28_x86_64.whl
npm ci --ignore-scripts --no-audit --no-fund

set -euo pipefail
test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
test ! -e public/_rust
cargo build --release --locked --manifest-path rust/backend/Cargo.toml \
  --features axis-ocr-onnx,axis-ocr-vips --bin tarkov-backend
cargo build --release --locked --manifest-path rust/cohort-worker/Cargo.toml \
  --bin tarkov-cohort-worker --bin tarkov-leaderboard
npm run rust:ui:build
for page in account admin community compare home leaderboard player population support; do
  node "scripts/build-rust-$page-client.mjs"
done

python3 scripts/package-rust-site.py "$RUNNER_TEMP/onnx.whl" "$RUNNER_TEMP/site"
