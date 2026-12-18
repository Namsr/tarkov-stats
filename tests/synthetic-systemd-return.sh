#!/bin/bash
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
[[ $(id -u) == 0 && $(cat /proc/1/comm) == systemd && -r /sys/fs/cgroup/cgroup.controllers ]]
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted ]] || { echo 'Dedicated GitHub-hosted VM only' >&2; exit 64; }
[[ ${GITHUB_RUN_ID:-} =~ ^[0-9]{1,20}$ && ${GITHUB_RUN_ATTEMPT:-} =~ ^[0-9]{1,5}$ ]]
p="synthetic-return-$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT"
d="/run/$p"
u=/run/systemd/system
units=("$p-rust.service" "$p-grant.service" "$p-controller.service" "$p-recovery.service" "$p-recovery.timer" "$p-engine.service" "$p-admission.service")
if [[ ${1:-} == --cleanup ]]; then
  # The same job created this exact root-only prefix, never follow a link.
  [[ ! -L $d ]]
  if [[ ! -e $d ]]; then
    for x in "${units[@]}"; do [[ ! -e $u/$x && ! -L $u/$x ]]; done
    exit 0
  fi
  [[ -d $d && $(stat -c '%u:%a' -- "$d") == 0:700 ]]
  [[ -f $d/creator && ! -L $d/creator && $(<"$d/creator") == "$p" ]]
  for x in "${units[@]}"; do [[ ! -L $u/$x && ( ! -e $u/$x || -f $u/$x ) ]]; done
  # Near startup failure, verify and stop just the unit files that exist.
  existing=()
  for x in "${units[@]}"; do [[ ! -f $u/$x ]] || existing+=("$x"); done
  if ((${#existing[@]})); then
    timeout 6s systemctl daemon-reload
    if [[ -f $u/${units[4]} ]]; then timeout 5s systemctl stop "${units[4]}"; fi
    timeout 8s systemctl stop "${existing[@]}"
    for x in "${existing[@]}"; do
      state=$(timeout 2s systemctl show "$x" --property=ActiveState --value)
      [[ $state == inactive || $state == failed ]]
    done
    for x in "${existing[@]}"; do rm -- "$u/$x"; done
    timeout 6s systemctl daemon-reload
  fi
  rm -f -- "$d/ready" "$d/grant" "$d/dispatched" "$d/roles.json" "$d/authority.py"
  rm -- "$d/creator"
  rmdir -- "$d"
  exit 0
fi
[[ $# == 0 ]]
for x in "${units[@]}"; do [[ ! -e $u/$x && ! -L $u/$x ]]; done
umask 077
mkdir -m 700 -- "$d"
printf '%s\n' "$p" > "$d/creator"
/usr/bin/python3 -I -B tests/synthetic-owner-authority.py --test
install -m 0600 tests/synthetic-owner-authority.py "$d/authority.py"
printf '%s\n' '{"o":"stopped","w":"healthy","e":"ready","foreign_writers":0}' > "$d/roles.json"
cat > "$u/$p-engine.service" <<UNIT
[Service]
Type=oneshot
RemainAfterExit=true
TimeoutStopSec=3s
ExecStart=/usr/bin/true
UNIT
cat > "$u/$p-admission.service" <<UNIT
[Unit]
After=$p-engine.service
BindsTo=$p-engine.service
[Service]
Type=oneshot
RemainAfterExit=true
TimeoutStopSec=3s
ExecStart=/usr/bin/true
UNIT
cat > "$u/$p-rust.service" <<UNIT
[Unit]
Requires=$p-admission.service
BindsTo=$p-admission.service $p-engine.service
After=$p-admission.service $p-engine.service
[Service]
TimeoutStopSec=3s
Type=oneshot
RemainAfterExit=true
ExecStart=/usr/bin/touch $d/ready
ExecStop=/usr/bin/rm -f $d/ready
UNIT
cat > "$u/$p-grant.service" <<UNIT
[Unit]
Requires=$p-rust.service
After=$p-rust.service
[Service]
TimeoutStopSec=3s
Type=oneshot
RemainAfterExit=true
ExecStart=/usr/bin/test -f $d/ready
ExecStart=/usr/bin/python3 -I -B $d/authority.py $d
UNIT
cat > "$u/$p-controller.service" <<UNIT
[Service]
TimeoutStopSec=3s
Type=exec
ExecStart=/bin/bash -ec '/usr/bin/systemctl --no-block stop $p-rust.service; /usr/bin/touch $d/dispatched; exec /usr/bin/sleep 30'
UNIT
cat > "$u/$p-recovery.service" <<UNIT
[Unit]
ConditionPathExists=$d/dispatched
[Service]
TimeoutStopSec=3s
Type=oneshot
RemainAfterExit=true
TimeoutStartSec=10
ExecStart=/bin/bash -ec '/usr/bin/systemctl show $p-controller.service --property=Result --value | /usr/bin/grep -qx signal'
ExecStart=/usr/bin/systemctl start $p-grant.service
UNIT
cat > "$u/$p-recovery.timer" <<UNIT
[Timer]
OnActiveSec=12s
AccuracySec=100ms
Unit=$p-recovery.service
UNIT
systemd-analyze verify "${units[@]/#/$u/}"
systemctl daemon-reload
systemctl start "$p-rust.service"
[[ -f $d/ready && ! -e $d/grant ]]
systemctl start "$p-recovery.timer" "$p-controller.service"
for ((i=0;i<30;i++)); do
  [[ -f $d/dispatched && ! -e $d/ready ]] && break
  sleep .1
done
[[ -f $d/dispatched && ! -e $d/ready && ! -e $d/grant ]]
systemctl kill --signal=KILL "$p-controller.service"
recovery_complete() {
  local received actual_invocation controller_result
  [[ -f $d/ready && -f $d/grant ]] || return 1
  [[ $(<"$d/grant") == synthetic-grant-v1 ]] || return 1
  received=$(timeout 2s systemctl show "$p-recovery.service" \
    --property=ActiveState,SubState,InvocationID,Result) || return 1
  grep -Fxq 'ActiveState=active' <<<"$received" || return 1
  grep -Fxq 'SubState=exited' <<<"$received" || return 1
  grep -Fxq 'Result=success' <<<"$received" || return 1
  actual_invocation=$(sed -n 's/^InvocationID=//p' <<<"$received") || return 1
  [[ $actual_invocation =~ ^[[:xdigit:]]{32}$ && ! $actual_invocation =~ ^0+$ ]] || return 1
  timeout 2s systemctl is-active --quiet "$p-rust.service" || return 1
  timeout 2s systemctl is-active --quiet "$p-grant.service" || return 1
  controller_result=$(timeout 2s systemctl show "$p-controller.service" \
    --property=Result,ExecMainStatus) || return 1
  grep -Fxq 'Result=signal' <<<"$controller_result" || return 1
  grep -Fxq 'ExecMainStatus=9' <<<"$controller_result"
}
deadline=$((SECONDS + 18))
verified=false
while ((SECONDS < deadline)); do
  if recovery_complete; then verified=true; break; fi
  sleep .1
done
[[ $verified == true ]]
echo 'PASS: PID1 independently returned synthetic Rust then PvP grant after controller kill; no nightly unit or production inputs'
