#!/usr/bin/env bash
# Hosted, isolated fixture. Downloads are read-only; there is no publish path.
set -euo pipefail
private=()
if [[ "$#" == 2 && "$1" == --private-attested ]]; then
  shift
  private=(--private-attested)
  scratch=$(python3 scripts/private_fixture_context.py scratch)
  expected_source=$(python3 scripts/private_fixture_context.py source)
  dir=$(mktemp -d "$scratch/compose-rollback.XXXXXXXX")
  mkdir -m 700 "$dir/docker-client"
  d=(env -i HOME=/nonexistent PATH=/usr/bin:/bin:/usr/local/bin "DOCKER_CONFIG=$dir/docker-client"
     docker --host unix:///var/run/docker.sock)
else
  [[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
  [[ "${GITHUB_REPOSITORY:-}" == Namsr/tarkov-stats && "${GITHUB_EVENT_NAME:-}" == push ]]
  [[ "${GITHUB_REF:-}" == refs/heads/dot/rust-site-image-preview ]]
  [[ "${GITHUB_SHA:-}" =~ ^[0-9a-f]{40}$ ]]
  expected_source=$GITHUB_SHA
  dir=$(mktemp -d "$RUNNER_TEMP/compose-rollback.XXXXXXXX")
  d=(docker --host unix:///var/run/docker.sock)
fi
trap 'rm -rf -- "$dir"' EXIT
[[ "${1:-}" == tarkovstats-native-site-preview:ci && "$#" == 1 ]]
candidate=$("${d[@]}" image inspect --format '{{.Id}}' "$1")
revision=$("${d[@]}" image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$1")
[[ "$revision" == "$expected_source" ]]
printf 'candidate: revision %s, runner-local OCI ID %s\n' "$revision" "$candidate"

load_prior() {
 local name=$1 source=$2 archive=$3 manifest=$4
 local url="https://github.com/Namsr/tarkov-stats/releases/download/container-$source/web.tar.gz"
 local file="$dir/$name.tar.gz"
 curl -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
   --retry 2 --connect-timeout 15 --max-time 180 --output "$file" "$url"
 python3 scripts/native-image-identity.py "$file" --revision "$source" --archive-sha "sha256:$archive" \
   --image-id "sha256:$manifest" > "$dir/$name.json"
 cat "$dir/$name.json"
 "${d[@]}" image load --input "$file"
}
current=2438642eff761f5121b68a9a32d7d21860d86674
rollback=b4dda8ec96d09d2f465855aeb0942e7ef782eb92
current_manifest=648c7b66086f448b5cd9bb0d59a01782a631a26084166f22fc61cf992a130a07
rollback_manifest=0a4cafbd0c90901fb4d746a41ed4150486753fd3075ce26d6bf11a6d9c2f57c6
if (( ${#private[@]} )); then
  # The private daemon already has independently verified immutable images.
  # Never import old release archive tags or fetch anything in this mode.
  current_config=sha256:873f374e1dcb4d5e183e104bc2db62c8bdeadc6c8b743c0e8598773242265842
  rollback_config=sha256:848324a3a6b839661095a05e09505de9a9c6efa2117063bd8dc8450ea0433575
else
  load_prior current "$current" 031f3a1e3e62a5b1423645a88d4585ffad7c20a8f34abff26602f68a2e33d6e6 "$current_manifest" &
  a=$!
  load_prior rollback "$rollback" 468b661e392774f3bfa527986982f239a912cce1ec9b71ff4c7ce5f33c6439dd "$rollback_manifest" &
  b=$!
  wait "$a"; wait "$b"
  current_config=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["config_digest"])' "$dir/current.json")
  rollback_config=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["config_digest"])' "$dir/rollback.json")
  "${d[@]}" pull --platform linux/amd64 caddy@sha256:040e9f7480b80b6d4a7e5013a21159b950a63dcbdb956e38abe2387fb28d9ec0
fi
caddy=$("${d[@]}" image inspect --format '{{.Id}}' caddy@sha256:040e9f7480b80b6d4a7e5013a21159b950a63dcbdb956e38abe2387fb28d9ec0)
"${d[@]}" compose version
time python3 scripts/native-compose-axis-gate.py "${private[@]}" --current-id "sha256:$current_manifest" --current-config-id "$current_config" \
 --rollback-id "sha256:$rollback_manifest" --rollback-config-id "$rollback_config" \
 --candidate-id "$candidate" --caddy-id "$caddy" --native-candidate --caddyfile ops/Caddyfile
