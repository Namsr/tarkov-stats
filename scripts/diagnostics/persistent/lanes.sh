#!/usr/bin/env bash
# One ephemeral hosted runner. No service files, persistent users, credentials or deploy steps.
set -euo pipefail
work=$1
[[ $work =~ ^/var/tmp/persistent\.[A-Za-z0-9]{8}$ ]]
app=$work/app
out=$RUNNER_TEMP/evidence
[[ $(stat -fc %T /sys/fs/cgroup) == cgroup2fs && $(cat /proc/1/comm) == systemd ]]
# Never reuse the runner account (possibly UID 1001) or any occupied identity.
id_num=65534
test "$(getent passwd "$id_num" | cut -d: -f1,3,4)" = "nobody:$id_num:$id_num"
test "$(getent group "$id_num" | cut -d: -f1,3)" = "nogroup:$id_num"
test "$(id -u)" != "$id_num"
test "$(id -g)" != "$id_num"
net=$(readlink /proc/self/ns/net)
ipc=$(readlink /proc/self/ns/ipc)

manifest() {
  (cd "$app" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)
}
identity=$(manifest)
echo "App SHA256 manifest digest: $identity"
serial="$out/units.log"
unit=
invocation=
owned() {
  [[ -n $unit && $(systemctl show "$unit" -p WorkingDirectory --value) == "$app" &&
     ( -z $invocation || $(systemctl show "$unit" -p InvocationID --value) == "$invocation" ) ]]
}
cleanup() {
  if owned; then
    sudo -n systemctl stop "$unit" || :
    sudo -n systemctl reset-failed "$unit" 2>/dev/null || :
  fi
}
trap cleanup EXIT
trap 'exit 1' INT TERM

for lane in typescript1 rust1 rust2 typescript2; do
  occupied=$(find /proc -ignore_readdir_race -maxdepth 1 -type d \( -uid "$id_num" -o -gid "$id_num" \) -print -quit)
  test -z "$occupied"
  name="ts-persistent-$lane.service"
  cg="/sys/fs/cgroup/system.slice/$name"
  [[ ! -e $cg && $(systemctl show "$name" -p LoadState --value) == not-found ]]
  echo "START $lane $(date +%s)" | tee -a "$serial"
  # Precreate the descriptors as runner-owned. Only systemd opens them for output.
  result="$work/$lane.json"
  log="$work/$lane.log"
  (umask 077; set -C; : >"$result"; : >"$log")
  unit=$name
  invocation=
  sudo -n systemd-run --unit="$name" --service-type=oneshot --remain-after-exit --no-block \
    -p User="$id_num" -p Group="$id_num" -p WorkingDirectory="$app" \
    -p CPUQuota=50% -p CPUQuotaPeriodSec=100ms -p MemoryMax=896M -p MemorySwapMax=0 -p TasksMax=128 \
    -p PrivateNetwork=yes -p PrivateIPC=yes -p PrivateDevices=yes -p NoNewPrivileges=yes -p CapabilityBoundingSet= \
    -p ProtectProc=invisible -p ProtectSystem=strict -p ProtectHome=yes -p 'InaccessiblePaths=-/dev/shm' -p TemporaryFileSystem=/run:ro,nosuid,nodev,noexec,size=1m,mode=0000 \
    -p ReadOnlyPaths="$app" -p TemporaryFileSystem=/tmp:rw,noexec,nosuid,nodev,size=384m,mode=1777 \
    -p TemporaryFileSystem="$app/.next/cache:rw,noexec,nosuid,nodev,size=32m,mode=0700,uid=$id_num,gid=$id_num" \
    -p TimeoutStartSec=720s -p TimeoutStopSec=15s -p KillMode=control-group \
    -p StandardOutput=file:"$result" -p StandardError=file:"$log" \
    /usr/bin/env -i NODE_ENV=production NEXT_TELEMETRY_DISABLED=1 PATH="$app/bin:/usr/bin:/bin" HOME=/tmp \
    HOME_COUNTER_SAMPLER=true RUST_REQUIRE_COHORT_CONTRACT=true \
    RUST_API_BIN="$app/bin/tarkov-backend" RUST_COHORT_BIN="$app/bin/tarkov-cohort-worker" \
    BENCHMARK_SOURCE_REVISION="$SOURCE" APP_DIGEST="$identity" HOST_NET="$net" HOST_IPC="$ipc" \
    "$app/bin/node" --experimental-strip-types --experimental-sqlite scripts/benchmark-rust-persistent-http.mjs \
    --backend "${lane%?}" --rows 30000 --iterations 20 --repetition "${lane: -1}"
  owned
  for _ in {1..50}; do
    candidate=$(systemctl show "$unit" -p InvocationID --value)
    if [[ $candidate =~ ^[0-9a-f]{32}$ && ! $candidate =~ ^0+$ ]]; then
      invocation=$candidate
      break
    fi
    sleep .1
  done
  test -n "$invocation"
  owned
  limit=$((SECONDS + 760))
  observed=no
  while (( SECONDS < limit )); do
    state=$(systemctl show "$unit" --property=ActiveState --value)
    case "$state" in active|failed) break ;; esac
    if [[ $observed == no && -e $cg/memory.swap.max && -s $log ]]; then
      for f in cpu.max memory.max memory.swap.max pids.max; do
        echo "$f=$(cat "$cg/$f")" >>"$serial"
      done
      observed=yes
    fi
    sleep 1
  done
  systemctl show "$unit" -p Result -p ExecMainStatus -p ExecMainCode -p ActiveState -p SubState -p MainPID \
    -p InvocationID -p CPUUsageNSec -p MemoryPeak >"$work/$lane.status"
  cat "$work/$lane.status" | tee -a "$serial"
  cp "$log" "$result" "$out/"
  # RemainAfterExit pins the terminal record until collected, not a live worker.
  for value in Result=success ExecMainCode=1 ExecMainStatus=0 ActiveState=active SubState=exited MainPID=0; do
    grep -Fxq "$value" "$work/$lane.status"
  done
  grep -Fxq "InvocationID=$invocation" "$work/$lane.status"
  test "$observed" = yes
  owned
  sudo -n systemctl stop "$unit"
  for _ in {1..50}; do
    [[ ! -e $cg && $(systemctl show "$unit" -p LoadState --value) == not-found ]] && break
    sleep .1
  done
  [[ ! -e $cg && $(systemctl show "$unit" -p LoadState --value) == not-found ]]
  unit=
  echo "REAPED $lane $(date +%s)" | tee -a "$serial"
done
test "$(manifest)" = "$identity"
"$app/bin/node" "$app/scripts/diagnostic.mjs" "$out" "$identity" >"$work/summary.json"
test -s "$work/summary.json"
cp "$work/summary.json" "$out/"
cat "$out/summary.json"
