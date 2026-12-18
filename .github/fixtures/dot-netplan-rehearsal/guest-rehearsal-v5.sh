#!/bin/bash
set -Eeuo pipefail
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
exec 9>/run/tarkov-netplan-rehearsal.lock
flock -n 9
[[ -e /run/tarkov-netplan-prepared && ! -e /run/tarkov-netplan-advance-attempted ]]
cmp -s /proc/sys/kernel/random/boot_id /run/tarkov-netplan-prepared
assert_versions 1.0-2ubuntu1.2
: >/run/tarkov-netplan-advance-attempted
ip -j address show >/run/tarkov-netplan-before-address.json
ip -j route show table all >/run/tarkov-netplan-before-route.json
systemctl show ssh.service systemd-networkd.service -p Id -p MainPID -p InvocationID -p ActiveState >/run/tarkov-netplan-before-units
files=()
for p in "${packages[@]}"; do files+=("$M/fixed/$p.deb"); done
dpkg --install "${files[@]}" 2>&1 | tee /run/tarkov-netplan-dpkg.log
if grep -Fq 'Netplan could not re-generate network configuration' /run/tarkov-netplan-dpkg.log; then
  exit 75
else
  [[ $? == 1 ]]
fi
assert_versions 1.1.2-8ubuntu1~24.04.3
audit=$(dpkg --audit) || exit 75
[[ -z "$audit" ]]
timeout -k 3s 30s systemctl daemon-reload
systemctl -q is-active ssh.service
systemctl -q is-active systemd-networkd.service
systemctl show ssh.service systemd-networkd.service -p Id -p MainPID -p InvocationID -p ActiveState | cmp - /run/tarkov-netplan-before-units
ip -j route show table all | cmp - /run/tarkov-netplan-before-route.json
# Exclude changing DHCP lifetime/counters, retain address family/scope/label.
ip -j address show | python3 -c 'import json,sys
def key(a): return [(x["ifname"], [(q.get("family"),q.get("local"),q.get("prefixlen"),q.get("scope")) for q in x.get("addr_info",[])]) for x in a]
with open("/run/tarkov-netplan-before-address.json") as f: assert key(json.load(f)) == key(json.load(sys.stdin))'
printf '%s\n' ADVANCED_GUEST_MANAGER_AND_NETWORK_STABLE
