#!/bin/bash
set -Eeuo pipefail
phase=guest_entry
trap 'rc=$?; printf "GUEST_REHEARSAL_HOLD:%s:%s\n" "$phase" "$rc" >&2' ERR
export LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin
[[ $EUID == 0 && $# == 1 && -r /run/tarkov-netplan-disposable-guest ]]
[[ $(</run/tarkov-netplan-disposable-guest) == tarkov-noble-netplan-synthetic-v1 ]]
[[ "$1" == prepare || "$1" == advance || "$1" == check-restored ]]
. /etc/os-release
[[ $ID == ubuntu && $VERSION_CODENAME == noble && $(dpkg --print-architecture) == amd64 ]]
[[ $(systemctl --version | sed -n '1s/^systemd \([0-9][0-9]*\).*/\1/p') == 255 ]]
systemctl -q is-active systemd-networkd
find /run/systemd/network -maxdepth 1 -type f -regex '.*-netplan.*\.\(network\|netdev\)' -print -quit | grep -q .
M=/mnt/netplan-media
mountpoint -q "$M"
(cd "$M"; sha256sum --strict -c SHA256SUMS)
packages=(libnetplan1 netplan-generator netplan.io python3-netplan)
assert_versions() {
  local p
  for p in "${packages[@]}"; do
    [[ $(dpkg-query -W -f='${db:Status-Abbrev} ${Version}' "$p") == "ii  $1" ]] || return 75
  done
}
if [[ "$1" == check-restored ]]; then
  assert_versions 1.0-2ubuntu1.2
  audit=$(dpkg --audit) || exit 75
  [[ -z "$audit" ]]
  systemctl -q is-active ssh.service
  systemctl -q is-active systemd-networkd.service
  printf '%s\n' RESTORED_OLD_CONFIGURED_GUEST
  exit
fi
if [[ "$1" == prepare ]]; then
  exec 9>/run/tarkov-netplan-rehearsal.lock
  flock -n 9
  [[ ! -e /run/tarkov-netplan-prepared ]]
  files=()
  for p in "${packages[@]}"; do files+=("$M/original/$p.deb"); done
  # Only the disposable guest may be downgraded. No network package resolver.
  if ! assert_versions 1.0-2ubuntu1.2; then
    dpkg --install "${files[@]}" 2>&1 | tee /run/tarkov-netplan-dpkg-prepare.log
    if grep -Fq 'Netplan could not re-generate network configuration' /run/tarkov-netplan-dpkg-prepare.log; then
      exit 75
    else
      [[ $? == 1 ]]
    fi
  fi
  assert_versions 1.0-2ubuntu1.2
  audit=$(dpkg --audit) || exit 75
  [[ -z "$audit" ]]
  printf '%s\n' "$(cat /proc/sys/kernel/random/boot_id)" >/run/tarkov-netplan-prepared
  printf '%s\n' PREPARED_OLD_PACKAGE_SET
  exit
fi
phase=guest_advance_lock
exec 9>/run/tarkov-netplan-rehearsal.lock
flock -n 9
[[ -e /run/tarkov-netplan-prepared && ! -e /run/tarkov-netplan-advance-attempted ]]
phase=guest_advance_same_boot
cat /proc/sys/kernel/random/boot_id | cmp -s - /run/tarkov-netplan-prepared
phase=guest_advance_old_versions
assert_versions 1.0-2ubuntu1.2
: >/run/tarkov-netplan-advance-attempted
phase=guest_before_network_snapshot
ip -j address show >/run/tarkov-netplan-before-address.json
route_capture() {
  local prefix=$1 phase=$2
  ip -4 -j route show table all >"$prefix.v4" ||
    { echo "GUEST_ROUTE_QUERY_HOLD:$phase:v4" >&2; return 75; }
  ip -6 -j route show table all >"$prefix.v6" ||
    { echo "GUEST_ROUTE_QUERY_HOLD:$phase:v6" >&2; return 75; }
  ip -4 -j route get 10.0.2.2 >"$prefix.peer" ||
    { echo "GUEST_ROUTE_QUERY_HOLD:$phase:isolated_peer" >&2; return 75; }
  ip -4 -j route show table main default >"$prefix.default_rows" ||
    { echo "GUEST_ROUTE_QUERY_HOLD:$phase:main_default_rows" >&2; return 75; }
  local mode
  mode=$(python3 -c 'import json,sys
routes=json.load(sys.stdin)
assert isinstance(routes, list)
assert all(isinstance(row, dict) and row.get("dst") == "default" for row in routes)
print("present" if routes else "absent")' <"$prefix.default_rows") || return 75
  local lookup_rc
  if ip -4 -j route get 192.0.2.1 >"$prefix.default" 2>"$prefix.default_stderr"; then
    [[ -s "$prefix.default" ]] || return 75
  else
    lookup_rc=$?
    if [[ "$mode" != absent || "$lookup_rc" != 2 ]] ||
       ! grep -Fxq 'RTNETLINK answers: Network is unreachable' "$prefix.default_stderr"; then
      echo "GUEST_ROUTE_QUERY_HOLD:$phase:unexpected_default_lookup" >&2
      return 75
    fi
    # In the isolated rehearsal only, an absent main default plus the exact
    # unreachable kernel reply is itself compared as a route lookup baseline.
    printf '[]\n' >"$prefix.default"
  fi
  printf 'GUEST_DEFAULT_ROUTE_BASELINE:%s:%s\n' "$phase" "$mode" >&2
}
route_capture /run/tarkov-netplan-before-route before
systemctl show ssh.service systemd-networkd.service -p Id -p MainPID -p InvocationID -p ActiveState >/run/tarkov-netplan-before-units
files=()
for p in "${packages[@]}"; do files+=("$M/fixed/$p.deb"); done
phase=guest_package_transaction
dpkg --install "${files[@]}" >/run/tarkov-netplan-dpkg.log 2>&1
phase=guest_package_generator
if grep -Fq 'Netplan could not re-generate network configuration' /run/tarkov-netplan-dpkg.log; then
  printf 'GUEST_REHEARSAL_HOLD:guest_package_generator:75\n' >&2
  exit 75
else
  [[ $? == 1 ]]
fi
phase=guest_package_versions_and_audit
assert_versions 1.1.2-8ubuntu1~24.04.3
audit=$(dpkg --audit) || exit 75
[[ -z "$audit" ]]
phase=guest_manager_reload
timeout -k 3s 30s systemctl daemon-reload >/run/tarkov-netplan-reload.log 2>&1
phase=guest_running_services
systemctl -q is-active ssh.service
systemctl -q is-active systemd-networkd.service
phase=guest_same_service_invocations
systemctl show ssh.service systemd-networkd.service -p Id -p MainPID -p InvocationID -p ActiveState | cmp -s - /run/tarkov-netplan-before-units
phase=guest_same_routes
route_capture /run/tarkov-netplan-after-route after
python3 - <<'ROUTES'
from collections import Counter
import json
from pathlib import Path
import sys
def data(side, family):
    path = Path(f"/run/tarkov-netplan-{side}-route.{family}")
    rows = json.loads(path.read_bytes())
    if not isinstance(rows, list) or not rows or any(not isinstance(row, dict) for row in rows):
        if family not in ("v6", "default_rows", "default") or rows != []:
            raise ValueError("unexpected route JSON")
    return rows
def canonical(rows):
    # Only a positive integral countdown may drift. Keep its presence, preserve
    # zero/unknown values and all other fields. Preserve sequence and duplicates.
    result = []
    for row in rows:
        item = dict(row)
        expires = item.get("expires")
        if type(expires) is int and expires > 0:
            item["expires"] = {"positive_countdown": True}
        result.append(json.dumps(item, sort_keys=True))
    return result
failed = False
for family in ("v4", "v6", "peer", "default_rows", "default"):
    old, new = data("before", family), data("after", family)
    a, b = canonical(old), canonical(new)
    diff = a != b
    print(f"NETPLAN_ROUTE_COMPARISON:{family}:raw_equal={old == new}:stable_equal={not diff}:removed={sum((Counter(a)-Counter(b)).values())}:added={sum((Counter(b)-Counter(a)).values())}", file=sys.stderr)
    if diff:
        failed = True
if failed:
    raise SystemExit(75)
ROUTES
# Exclude changing DHCP lifetime/counters, retain address family/scope/label.
phase=guest_same_addresses
ip -j address show | python3 -c 'import json,sys
def key(a): return [(x["ifname"], [(q.get("family"),q.get("local"),q.get("prefixlen"),q.get("scope")) for q in x.get("addr_info",[])]) for x in a]
with open("/run/tarkov-netplan-before-address.json") as f: assert key(json.load(f)) == key(json.load(sys.stdin))'
printf '%s\n' ADVANCED_GUEST_MANAGER_AND_NETWORK_STABLE
