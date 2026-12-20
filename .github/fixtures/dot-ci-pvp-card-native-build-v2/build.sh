#!/usr/bin/env bash
# Build-only invocation for the exact non-main draft. No deployment, no production configuration.
set -euo pipefail
umask 077
export LC_ALL=C GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
die() { printf 'PVP_NATIVE_BUILD_HOLD %s\n' "$1" >&2; exit 75; }
[[ $# == 2 && ( $1 == --build || $1 == --prepare-only ) ]] || die usage
mode=$1
src=$(cd -- "$2" && pwd -P)
kit=$(cd -- "$(dirname -- "$0")" && pwd -P)
repo=Namsr/tarkov-stats
base=42840228121325c37234555e9e43e05a8bcdc63c
base_tree=bc2ef802ad2a5d4b71faeb2200c6a9e6528dcbc4
candidate=d76dc77aa3c350be469ebfe983a3e75f9e831327
candidate_tree=cd82c743c5f453c8b3126058f84cbe8474ce48a0
tool_source=36812f14e5df118c1b0b4d9c63004858a006b83b
tool_sha=ae94377c3ffe7c7abe31fbb06ec279e8d763dba7f6e05b51c2b70c9aa9cde653
patch_sha=7279998cfb6f12671d2aa566c923e85d426fa6546c9a5796a2a37218a8924e46
g() { command git --no-optional-locks -c core.autocrlf=false -c core.hooksPath=/dev/null -c commit.gpgsign=false -C "$src" "$@"; }
script_sha() { sha256sum -- "$1" | cut -d' ' -f1; }
patch_bytes() { base64 --decode -- "$kit/exact-pvp-card-only.patch.b64"; }
[[ $(patch_bytes | sha256sum | cut -d' ' -f1) == "$patch_sha" ]] || die patch_hash
[[ $(script_sha "$kit/package-rust-site.py") == "$tool_sha" ]] || die packager_hash

if [[ $mode == --build ]]; then
  [[ ${GITHUB_ACTIONS:-} == true && ${GITHUB_EVENT_NAME:-} == pull_request \
    && ${GITHUB_REPOSITORY:-} == "$repo" && ${GITHUB_RUN_ATTEMPT:-} == 1 \
    && ${RUNNER_ENVIRONMENT:-} == github-hosted && ${RUNNER_OS:-} == Linux \
    && ${RUNNER_ARCH:-} == X64 ]] || die runner_scope
  [[ ${GITHUB_RUN_ID:-} =~ ^[0-9]+$ && ${RUNNER_TEMP:-} == /* && -d "$RUNNER_TEMP" ]] || die runner_paths
  [[ -f ${GITHUB_EVENT_PATH:-} ]] || die event_source
  python3 - "$GITHUB_EVENT_PATH" "$kit" <<'PY'
import json,re,subprocess,sys
from pathlib import Path
p=Path(sys.argv[1])
assert p.is_file() and p.stat().st_size <= 1024*1024
e=json.loads(p.read_bytes())
pr=e["pull_request"]
base,head=pr["base"],pr["head"]
project="Namsr/tarkov-stats"
assert e["action"]=="opened" and e["repository"]["full_name"]==project and pr["draft"] is True
assert (base["repo"]["full_name"],base["ref"],base["sha"])==(project,"dot-ci-systemd-base-744343a9","a2b014501fea27ac4389bbd23fbdce26fa52c3bf")
assert (head["repo"]["full_name"],head["ref"])==(project,"dot-ci-pvp-card-native-build-v2")
assert re.fullmatch("[0-9a-f]{40}",head["sha"])
assert subprocess.check_output(["git","-C",sys.argv[2],"rev-parse","HEAD"],text=True).strip()==head["sha"]
PY
fi

[[ $(g rev-parse --show-toplevel) == "$src" ]] || die source_root
[[ $(g rev-parse HEAD) == "$base" && $(g rev-parse 'HEAD^{tree}') == "$base_tree" ]] || die source_base
if g symbolic-ref -q HEAD >/dev/null; then die source_not_detached; fi
[[ -z $(g status --porcelain=v1 --untracked-files=all) && ! -e "$src/public/_rust" ]] || die not_fresh
declare -a paths=() after=()
while IFS=$'\t' read -r name old new; do
  [[ $(g rev-parse "HEAD:$name") == "$old" && $(g hash-object --no-filters -- "$src/$name") == "$old" ]] || die preimage
  paths+=("$name")
  after+=("$new")
done <<'SCOPE'
components/LeaderboardPreview.tsx	1675140835ad6d79814523b08b0fdf0498591d73	317dfd221fc96b11923c5584c93167970d1d5b05
lib/i18n/messages.json	295129f7decf2e8619190897816af2a117937fbd	5984281a8c50887259e3019465afe9e6eef54383
rust/backend/src/leaderboard/preview.rs	6f2b91814d21727ef4871db2cebb43ae20894f45	f67180c5da6879472ff714617788e0b360b2f931
rust/backend/src/leaderboard/preview/persistent.rs	3adb2fd969f0f6ef42c0d6ea39700b1a79bcd1e9	3d2b2a102c7717d12cd9b8953b15dcdc9a1f2a5a
types/leaderboard-preview.ts	0fca342836bbdad6e6b35029dcafa07bc847be32	64afd42ecdf3cb35cddff7062345064cad996185
SCOPE
[[ ${#paths[@]} == 5 ]] || die path_count
patch_bytes | g apply --index --check -
patch_bytes | g apply --index -
g diff --cached --check
[[ $(g diff --cached --name-only --no-renames) == "$(printf '%s\n' "${paths[@]}")" ]] || die staged_paths
g diff --quiet
for i in "${!paths[@]}"; do
  name=${paths[$i]}
  [[ $(g rev-parse ":$name") == "${after[$i]}" && $(g hash-object --no-filters -- "$src/$name") == "${after[$i]}" ]] || die postimage
done
[[ $(g write-tree) == "$candidate_tree" ]] || die candidate_tree
revision=$(
  printf '%s\n' 'PvP leaderboard card: use the published row when the profile is missing' |
    GIT_AUTHOR_NAME='TarkovStats candidate build' GIT_AUTHOR_EMAIL=build@invalid.example \
    GIT_COMMITTER_NAME='TarkovStats candidate build' GIT_COMMITTER_EMAIL=build@invalid.example \
    GIT_AUTHOR_DATE='2026-12-20T14:20:00+00:00' GIT_COMMITTER_DATE='2026-12-20T14:20:00+00:00' \
    g commit-tree "$candidate_tree" -p "$base"
)
[[ $revision == "$candidate" ]] || die candidate_revision
g update-ref --no-deref HEAD "$candidate" "$base"
[[ $(g rev-parse HEAD^) == "$base" && -z $(g status --porcelain=v1 --untracked-files=all) ]] || die source_integrity
printf 'PVP_NATIVE_EXACT_SOURCE %s\n' "$revision"
[[ $mode == --build ]] || exit 0

buildroot=$(mktemp -d -- "$RUNNER_TEMP/pvp-card-native-build-v2.XXXXXXXX")
release="$RUNNER_TEMP/pvp-card-native-build-v2-site"
[[ ! -e $release && ! -L $release ]] || die output_already_exists
mkdir -m 700 -- "$buildroot/home" "$buildroot/tmp" "$buildroot/cargo" "$buildroot/rustup"
node_dir=$(dirname -- "$(command -v node)")
rustup_dir=$(dirname -- "$(command -v rustup)")
[[ $node_dir == /* && $rustup_dir == /* && $(uname -sm) == 'Linux x86_64' ]] || die tool_locations
fixed_path="$node_dir:$rustup_dir:/usr/bin:/bin"
clean() {
  env -i "PATH=$fixed_path" "HOME=$buildroot/home" "TMPDIR=$buildroot/tmp" LC_ALL=C \
    GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 \
    "CARGO_HOME=$buildroot/cargo" "RUSTUP_HOME=$buildroot/rustup" RUSTUP_TOOLCHAIN=1.98.1 \
    CARGO_NET_RETRY=2 CARGO_HTTP_TIMEOUT=60 CARGO_BUILD_JOBS=2 \
    "WASM_BINDGEN_BIN=$buildroot/wasm-bindgen" "$@"
}
[[ $(clean node --version) == v24.24.0 ]] || die node_pin
# rustup is preinstalled outside our private CARGO_HOME. Install only the pinned toolchain,
# without asking rustup to find or update its launcher in that empty home (#908).
rustup_bin="$rustup_dir/rustup"
clean timeout --kill-after=10s 12m "$rustup_bin" toolchain install \
  1.98.1 --profile minimal --target wasm32-unknown-unknown --no-self-update
private_bin="$buildroot/rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/bin"
selected_rustc=$(clean "$rustup_bin" which --toolchain 1.98.1 rustc)
selected_cargo=$(clean "$rustup_bin" which --toolchain 1.98.1 cargo)
[[ $selected_rustc == "$private_bin/rustc" && $selected_cargo == "$private_bin/cargo" \
  && -x "$selected_rustc" && -x "$selected_cargo" ]] || die pinned_toolchain_paths
fixed_path="$node_dir:$private_bin:$rustup_dir:/usr/bin:/bin"
[[ $(clean rustc --version) == 'rustc 1.98.1 '* ]] || die rust_pin
clean cargo --version
targets=$(clean "$rustup_bin" target list --installed --toolchain 1.98.1)
grep -Fxq 'wasm32-unknown-unknown' <<< "$targets" || die wasm_target_pin
cat > "$buildroot/toolchain-smoke.rs" <<'RS'
fn main() { print!("pvp-native-toolchain-smoke"); }
RS
clean rustc --crate-name pvp_native_toolchain_smoke --edition=2024 --target x86_64-unknown-linux-gnu \
  "$buildroot/toolchain-smoke.rs" -o "$buildroot/toolchain-smoke-host"
[[ $(clean "$buildroot/toolchain-smoke-host") == pvp-native-toolchain-smoke ]] || die native_toolchain_smoke
clean rustc --crate-name pvp_native_toolchain_smoke --edition=2024 --target wasm32-unknown-unknown \
  "$buildroot/toolchain-smoke.rs" -o "$buildroot/toolchain-smoke.wasm"
clean python3 - "$buildroot/toolchain-smoke.wasm" <<'PYSMOKE'
from pathlib import Path
import sys
with Path(sys.argv[1]).open("rb") as binary:
    assert binary.read(8)==bytes((0,97,115,109,1,0,0,0)) and binary.read(1)
PYSMOKE
printf '%s\n' PVP_NATIVE_PINNED_HOST_AND_WASM_TOOLCHAIN_SMOKE_OK

# Only the fixed public dependency URLs of #819; no image pulls or production credentials.
clean curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
  --retry 2 --connect-timeout 15 --max-time 100 --max-filesize 33554432 --output "$buildroot/bindgen.tgz" \
  https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.129/wasm-bindgen-0.2.129-x86_64-unknown-linux-musl.tar.gz
clean curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
  --retry 2 --connect-timeout 15 --max-time 120 --max-filesize 100663296 --output "$buildroot/onnx.whl" \
  https://files.pythonhosted.org/packages/34/35/e7f862dbacbc99fadd9b14a614e49c99bf0f35fd9927a82f096e3de33531/onnxruntime-1.30.0-cp312-cp312-manylinux_2_28_x86_64.whl
[[ $(script_sha "$buildroot/bindgen.tgz") == 82d12bb940e2d4e72e0d5605387fc1b8ca179044e012b620f0ce4e7440e8320e ]] || die wasm_bindgen_sha
[[ $(script_sha "$buildroot/onnx.whl") == fa688e7891a6aa206636fe7372e27ee75fd17713289f6b4fc7b190e0a7de9328 ]] || die onnx_sha
tar -xzf "$buildroot/bindgen.tgz" -C "$buildroot" --strip-components=1 --no-same-owner \
  wasm-bindgen-0.2.129-x86_64-unknown-linux-musl/wasm-bindgen
[[ -f "$buildroot/wasm-bindgen" && ! -L "$buildroot/wasm-bindgen" \
   && $(clean "$buildroot/wasm-bindgen" --version) == 'wasm-bindgen 0.2.129' ]] || die wasm_bindgen_pin
printf '%s\n' PVP_NATIVE_OFFICIAL_INPUTS_OK

cd -- "$src"
# npm metadata and crate versions come from the undisturbed exact 428 lockfiles.
clean npm ci --ignore-scripts --no-audit --no-fund
clean cargo build --release --locked --manifest-path rust/backend/Cargo.toml \
  --features axis-ocr-onnx,axis-ocr-vips --bin tarkov-backend
clean cargo build --release --locked --manifest-path rust/cohort-worker/Cargo.toml \
  --bin tarkov-cohort-worker --bin tarkov-leaderboard
clean npm run rust:ui:build
for page in account admin community compare home leaderboard player population support; do
  clean node "scripts/build-rust-$page-client.mjs"
done
g diff --quiet HEAD --
[[ $(g rev-parse HEAD) == "$candidate" && $(script_sha "$kit/package-rust-site.py") == "$tool_sha" ]] || die source_drift

# Upstream tool's own extracted test uses only its temporary DBs and loopback HTTP.
clean python3 "$kit/package-rust-site.py" "$buildroot/onnx.whl" "$release"
name="tarkovstats-$candidate-linux-x86_64.tar.gz"
(cd -- "$release"; sha256sum --check --strict -- "$name.sha256")
python3 - "$release" "$name" "$candidate" "$candidate_tree" "$base" "$tool_source" "$tool_sha" "$patch_sha" <<'PY'
import hashlib,json,sys,tarfile
from pathlib import Path
out=Path(sys.argv[1])
name,rev,tree,base,tool,tool_sha,patch_sha=sys.argv[2:]
assert {x.name for x in out.iterdir()}=={name,name+".sha256"}
assert all(p.is_file() and not p.is_symlink() for p in out.iterdir())
with tarfile.open(out/name,mode="r:gz") as t:
    members=t.getmembers()
    names={m.name for m in members}
    assert len(members)==len(names)==45 and all(m.isfile() for m in members)
    assert names.issuperset({"REVISION","SHA256SUMS","bin/tarkov-backend","bin/tarkov-cohort-worker","bin/tarkov-leaderboard","native/libonnxruntime.so.1.30.0","native/libvips-cpp.so.8.18.7","assets/axis-ocr/model.onnx","assets/axis-ocr/dictionary.json","public/_rust/arena/manifest.json","public/_rust/client/leaderboard/manifest.json"})
    assert t.extractfile("REVISION").read()==rev.encode()+b"\n"
with (out/name).open("rb") as f:
    archive=hashlib.file_digest(f,"sha256").hexdigest()
with (out/"provenance.json").open("x",encoding="utf-8") as f:
    json.dump(dict(applicationBase=base,applicationRevision=rev,applicationTree=tree,patchSha256=patch_sha,
                   packagingToolCommit=tool,packagingToolSha256=tool_sha,archiveSha256=archive,members=45,
                   scope="isolated-build-and-package-smoke-only"),f,sort_keys=True,indent=2)
    f.write("\n")
print("PVP_NATIVE_ARCHIVE_EXACT_COMPOSITION",archive)
PY
