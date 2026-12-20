#!/bin/bash
set -Eeuo pipefail
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C TZ=UTC
umask 077
phase=entry
trap 'printf "STAGE4_MEDIA_HOLD:%s\n" "$phase" >&2' ERR
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted &&
  ${GITHUB_REPOSITORY:-} == Namsr/tarkov-stats && ${GITHUB_EVENT_NAME:-} == pull_request &&
  ${GITHUB_RUN_ATTEMPT:-} == 1 && ${GITHUB_BASE_REF:-} == dot-ci-systemd-base-744343a9 &&
  ${GITHUB_HEAD_REF:-} == dot-ci-stage4-cloud-engine-witness-v1 && ${GITHUB_REF:-} =~ ^refs/pull/[0-9]+/merge$ ]]
here=$(dirname -- "$(realpath -e -- "$0")")
root=$(mktemp -d /tmp/stage4-media-XXXXXXXXXX)
identity=$(stat -c '%d:%i' "$root")
cleanup() {
  local rc=$?
  trap - EXIT
  if [[ $root =~ ^/tmp/stage4-media-[A-Za-z0-9]{10}$ && ! -L $root && $(stat -c '%d:%i' "$root") == "$identity" ]]; then
    rm -rf --one-file-system -- "$root" || rc=75
  else
    rc=75
  fi
  exit "$rc"
}
trap cleanup EXIT
mkdir -m 700 "$root/fixture" "$root/tools"
mkdir -m 700 "$root/fixture/media"
phase=tools_platform
[[ $(uname -m) == x86_64 ]]
[[ $(date +%F) > 2026-12-14 && $(date +%F) < 2026-12-30 ]]
phase=tools_space
[[ $(df -B1 --output=avail "$root/fixture/media" | tail -1) -ge 8589934592 ]]
phase=tools_inventory
p=()
[[ -x /usr/bin/qemu-img ]] || p+=(qemu-utils)
[[ -x /usr/bin/qemu-system-x86_64 ]] || p+=(qemu-system-x86)
[[ -x /usr/bin/xorriso ]] || p+=(xorriso)
[[ -x /usr/sbin/sfdisk ]] || p+=(fdisk)
[[ -x /usr/sbin/blkid ]] || p+=(util-linux)
[[ -x /usr/sbin/debugfs && -x /usr/sbin/e2fsck && -x /usr/sbin/mke2fs ]] || p+=(e2fsprogs)
/usr/bin/python3 -I -B -c 'import yaml' >/dev/null 2>&1 || p+=(python3-yaml)
if ((${#p[@]})); then
  phase=tools_suite
  awk '/^ID=/ {i++; if ($0=="ID=ubuntu" || $0=="ID=\"ubuntu\"") ib++}
       /^VERSION_CODENAME=/ {v++; if ($0=="VERSION_CODENAME=noble" || $0=="VERSION_CODENAME=\"noble\"") vb++}
       END {exit !(i==1 && ib==1 && v==1 && vb==1)}' /etc/os-release
  phase=tools_anchor_path
  ring="$here/ubuntu-noble-archive-2018.asc"
  [[ -f $ring && ! -L $ring && $(stat -c %s -- "$ring") == 1660 ]]
  phase=tools_anchor_metadata
  printf '%s  %s\n' '2a3cc57ab6b47626b496a101c29af6dfe54d54d03d613f2326b9f2a30a15c39b' "$ring" | /usr/bin/sha256sum --strict -c >/dev/null 2>&1
  mkdir -m 700 "$root/tools/archive-gnupg"
  phase=tools_anchor_fingerprint
  /usr/bin/timeout --kill-after=1s 5s /usr/bin/gpg --homedir "$root/tools/archive-gnupg" \
    --no-options --batch --no-autostart --no-auto-key-retrieve --no-default-keyring \
    --with-colons --with-fingerprint --show-keys "$ring" >"$root/tools/archive.status" 2>/dev/null
  awk -F: '$1=="pub" {p++; pending=1; if ($2 ~ /^[redi]$/) bad=1}
$1=="sub" {bad=1}
$1=="fpr" && pending {f++; pending=0; if ($10!="F6ECB3762474EDA9D21B7022871920D1991BC93C") bad=1}
END {exit (p==1 && f==1 && !bad ? 0 : 1)}' "$root/tools/archive.status"
  phase=tools_recipe
  {
    cat <<SRC
Types: deb
URIs: https://archive.ubuntu.com/ubuntu/
Suites: noble noble-updates noble-security
Components: main universe
Architectures: amd64
Signed-By:
SRC
    awk 'NF {print " " $0; next} {print " ."}' "$ring"
  } >"$root/tools/ubuntu.sources"
  mkdir -m 700 "$root/tools/apt-empty"
  cat >"$root/tools/apt.conf" <<APT
Dir::Etc::main "/dev/null";
Dir::Etc::parts "$root/tools/apt-empty";
APT::Sandbox::User "_apt";
APT::Update::Error-Mode "any";
APT::Get::AllowUnauthenticated "false";
Acquire::AllowWeakRepositories "false";
Acquire::AllowDowngradeToInsecureRepositories "false";
Acquire::https::Verify-Peer "true";
Acquire::https::Verify-Host "true";
APT
  opts=(-o "Dir::Etc::sourcelist=$root/tools/ubuntu.sources" -o "Dir::Etc::sourceparts=$root/tools/apt-empty" -o Acquire::Retries=0
        -o Acquire::https::Timeout=15 -o Acquire::https::AllowRedirect=false -o Acquire::http::AllowRedirect=false
        -o Acquire::AllowInsecureRepositories=false -o Acquire::Check-Valid-Until=true)
  phase=tools_sudo
  /usr/bin/timeout --kill-after=1s 5s /usr/bin/sudo -n /usr/bin/true >/dev/null 2>&1
  phase=tools_apt_update
  sudo -n /usr/bin/env "APT_CONFIG=$root/tools/apt.conf" /usr/bin/timeout --kill-after=5s 85s /usr/bin/apt-get "${opts[@]}" update >"$root/tools/apt-update.log" 2>&1
  phase=tools_apt_install
  sudo -n /usr/bin/env "APT_CONFIG=$root/tools/apt.conf" /usr/bin/timeout --kill-after=5s 95s /usr/bin/apt-get "${opts[@]}" -y --no-install-recommends --no-remove install "${p[@]}" >"$root/tools/apt-install.log" 2>&1
fi
phase=tools_postcheck
for tool in /usr/bin/{qemu-img,qemu-system-x86_64,xorriso} /usr/sbin/{sfdisk,blkid,debugfs,e2fsck,mke2fs}; do [[ -x $tool ]]; done
/usr/bin/python3 -I -B -c 'import yaml' >/dev/null 2>&1
phase=acquire
timeout --kill-after=5s 160s /bin/bash "$here/acquire.sh" "$root/fixture/media" noble
phase=engine_acquire
timeout --kill-after=5s 70s /bin/bash "$here/acquire.sh" "$root/fixture/media" engine
phase=one_cold_pair
timeout --kill-after=5s 1320s /usr/bin/python3 -I -B "$here/pair.py" --one-authorized-disposable-cold-pair "$root/fixture"
