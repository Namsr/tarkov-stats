#!/bin/bash
# Trusted fixed-branch hosted smoke. Not a sandbox for arbitrary pull requests.
set -euo pipefail
unset BASH_ENV ENV CDPATH
script=$(realpath "$0")
if [[ $# == 1 ]]; then
  inputs=$(realpath "$1")
  reports=$(mktemp -d "$RUNNER_TEMP/arena-hosted-reports.XXXXXXXX")
  trap 'rm -rf -- "$reports"' EXIT
  for mode in success failure term; do
    expected=0
    case "$mode" in failure) expected=42;; term) expected=143;; esac
    status=0
    bash "$script" --case "$mode" "$inputs" >"$reports/$mode" 2>&1 || status=$?
    if ((status != expected)); then
      printf 'ARENA_HOSTED_BAD_STATUS mode=%s wanted=%s got=%s\n' "$mode" "$expected" "$status" >&2
      exit 1
    fi
    grep -Fxq "ARENA_HOSTED_CLEAN mode=$mode status=$expected" "$reports/$mode"
    printf 'ARENA_HOSTED_CLEAN mode=%s status=%s\n' "$mode" "$status"
  done
  grep -Eq '^{"event":"rust_arena_ui_runtime_verified","sampleN":30,"assets":3,' "$reports/success"
  grep -Fxq 'ARENA_HOSTED_TERM_OBSERVED' "$reports/term"
  printf 'ARENA_HOSTED_DIAGNOSTIC_PASS sampleN=30 assets=3 failures=1 term=1\n'
  exit
fi

[[ $# == 3 && $1 == --case ]]
mode=$2 inputs=$3
case "$mode" in success|failure|term) ;; *) exit 64;; esac
stage=$(sudo -- mktemp -d /opt/tarkov-arena-diagnostic.XXXXXXXX)
unit="" launcher="" watcher="" target_pid="" target_cgroup=""
state=""
cleanup() {
  local rc=$? owner="" active="" load="" clean=1 n
  trap - EXIT
  trap '' INT TERM
  if [[ -n "$watcher" ]]; then kill "$watcher" 2>/dev/null || :; wait "$watcher" 2>/dev/null || :; fi
  if [[ -n "$unit" ]]; then
    owner=$(systemctl show -p WorkingDirectory --value "$unit.service" 2>/dev/null || :)
    if [[ "$owner" == "$stage" ]]; then
      target_pid=$(systemctl show -p MainPID --value "$unit.service" 2>/dev/null || :)
      target_cgroup=$(systemctl show -p ControlGroup --value "$unit.service" 2>/dev/null || :)
      sudo -- systemctl stop "$unit.service" || clean=0
    fi
    if [[ -n "$state" && -s "$state/observed" ]]; then
      read -r target_pid target_cgroup < "$state/observed"
    fi
    # Collection after stop can complete just after the stop job returns.
    for ((n=0;n<40;n++)); do
      clean_pid=1 clean_cgroup=1
      if [[ "$target_pid" =~ ^[1-9][0-9]+$ ]] && [[ -e "/proc/$target_pid" ]]; then clean_pid=0; fi
      if [[ -d "/sys/fs/cgroup/system.slice/$unit.service" ]]; then clean_cgroup=0; fi
      active=$(systemctl show -p ActiveState --value "$unit.service" 2>/dev/null || :)
      load=$(systemctl show -p LoadState --value "$unit.service" 2>/dev/null || :)
      if ((clean_pid && clean_cgroup)) && [[ "$active" == inactive && "$load" == not-found ]]; then break; fi
      sleep 0.1
    done
    ((n < 40)) || clean=0
  fi
  if [[ -n "$launcher" ]]; then wait "$launcher" 2>/dev/null || :; fi
  if ((clean)); then sudo -- rm -rf -- "$stage" || clean=0; fi
  [[ ! -e "$stage" ]] || clean=0
  if [[ -n "$state" ]]; then rm -rf -- "$state" || clean=0; fi
  if ((clean)); then
    printf 'ARENA_HOSTED_CLEAN mode=%s status=%s\n' "$mode" "$rc"
  else
    printf 'ARENA_HOSTED_CLEANUP_FAILED mode=%s\n' "$mode" >&2
    ((rc != 0)) || rc=1
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
state=$(mktemp -d "$RUNNER_TEMP/arena-hosted-case.XXXXXXXX")
sudo -- chmod 0755 "$stage"
sudo -- install -d -m 0755 "$stage/fixture"
outer_netns=$(readlink /proc/self/ns/net)
outer_run_device=$(stat -c %d /run)
if [[ "$mode" == success ]]; then
  expected=554e2a5f5914bd09f28acadd2b0a96e9010cd3e5b15c83de8c175fea958a1e36
  [[ "$(git hash-object scripts/verify-rust-http-runtime.mjs)" == 2dffb02ff074b5e0dc8f895865cff02f0e178009 ]]
  sudo -- install -d -m 0755 "$stage"/{bin,scripts,lib/arena,types,public/_rust/arena/"$expected"}
  # Read with runner permissions before elevating the destination write.
  stage_file() {
    sudo -- tee "$stage/$2" < "$1" > /dev/null
    sudo -- chmod "$3" "$stage/$2"
  }
  stage_file "$(command -v node)" bin/node 0755
  for file in bin/{tarkov-backend,tarkov-cohort-worker}; do stage_file "$inputs/$file" "$file" 0755; done
  for file in scripts/verify-rust-http-runtime.mjs lib/arena/storage.ts lib/storage-json.ts types/arena.ts; do
    stage_file "$file" "$file" 0644
  done
  stage_file scripts/diagnostics/arena-host-smoke.sh scripts/arena-host-smoke.sh 0644
  for file in public/_rust/arena/manifest.json public/_rust/arena/"$expected"/{tarkov_ui.css,tarkov_ui.js,tarkov_ui_bg.wasm}; do
    stage_file "$inputs/$file" "$file" 0644
  done
  payload=(/usr/bin/sh "$stage/scripts/arena-host-smoke.sh"
           "$stage/bin/node" "$stage/bin/tarkov-backend" "$stage/bin/tarkov-cohort-worker" "$outer_netns" "$outer_run_device")
elif [[ "$mode" == failure ]]; then
  payload=(/usr/bin/sh -c 'exit 42')
else
  payload=(/usr/bin/sleep 30)
fi
unit="tarkov-arena-diagnostic-${stage##*.}"
sudo -- systemd-run --service-type=exec --wait --pipe --collect --unit="$unit" \
  --working-directory="$stage" --property=DynamicUser=yes --property=ProtectHome=yes \
  --property=PrivateNetwork=yes --property=ProtectSystem=strict \
  --property=NoNewPrivileges=yes --property=CapabilityBoundingSet= \
  --property=PrivateDevices=yes --property=TemporaryFileSystem='/run:ro,nosuid,nodev,noexec,size=1M' \
  --property=TemporaryFileSystem="$stage/fixture:rw,noexec,nosuid,nodev,size=64M,mode=1777" \
  --property=CPUQuota=100% --property=MemoryMax=896M --property=MemorySwapMax=0 \
  --property=TasksMax=128 --property=RuntimeMaxSec=100 --property=TimeoutStopSec=8 --property=KillMode=control-group \
  /usr/bin/env -i PATH=/usr/bin "${payload[@]}" < /dev/null &
launcher=$!
if [[ "$mode" == term ]]; then
  case_shell=$BASHPID
  (
    for ((n=0;n<100;n++)); do
      owner=$(systemctl show -p WorkingDirectory --value "$unit.service" 2>/dev/null || :)
      pid=$(systemctl show -p MainPID --value "$unit.service" 2>/dev/null || :)
      cgroup=$(systemctl show -p ControlGroup --value "$unit.service" 2>/dev/null || :)
      if [[ "$owner" == "$stage" && "$pid" =~ ^[1-9][0-9]+$ &&
            "$cgroup" == "/system.slice/$unit.service" ]] &&
         [[ -d "/proc/$pid" && -d "/sys/fs/cgroup$cgroup" ]]; then
        printf '%s %s\n' "$pid" "$cgroup" > "$state/observed"
        printf 'ARENA_HOSTED_TERM_OBSERVED\n'
        kill -TERM "$case_shell"
        exit
      fi
      sleep 0.075
    done
  ) &
  watcher=$!
fi
status=0
wait "$launcher" || status=$?
launcher=""
exit "$status"
