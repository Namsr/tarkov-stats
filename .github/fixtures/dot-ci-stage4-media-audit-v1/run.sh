#!/bin/bash
set -Eeuo pipefail
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C TZ=UTC
umask 077
phase=entry
trap 'printf "STAGE4_MEDIA_HOLD:%s\n" "$phase" >&2' ERR
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted &&
  ${GITHUB_REPOSITORY:-} == Namsr/tarkov-stats && ${GITHUB_EVENT_NAME:-} == pull_request &&
  ${GITHUB_RUN_ATTEMPT:-} == 1 && ${GITHUB_BASE_REF:-} == dot-ci-systemd-base-744343a9 &&
  ${GITHUB_HEAD_REF:-} == dot-ci-stage4-media-audit-v1 && ${GITHUB_REF:-} =~ ^refs/pull/[0-9]+/merge$ ]]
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
mkdir -m 700 "$root"/{media,audit,seal}
phase=acquire
timeout --kill-after=5s 160s /bin/bash "$here/acquire.sh" "$root/media" noble
phase=tools
p=()
[[ -x /usr/bin/qemu-img ]] || p+=(qemu-utils)
[[ -x /usr/sbin/sfdisk ]] || p+=(fdisk)
[[ -x /usr/sbin/blkid ]] || p+=(util-linux)
[[ -x /usr/sbin/debugfs && -x /usr/sbin/e2fsck ]] || p+=(e2fsprogs)
/usr/bin/python3 -I -B -c 'import yaml' >/dev/null 2>&1 || p+=(python3-yaml)
if ((${#p[@]})); then
  grep -qx VERSION_CODENAME=noble /etc/os-release
  ring=/usr/share/keyrings/ubuntu-archive-keyring.gpg
  [[ -f $ring && ! -L $ring && $(stat -c '%u:%a' "$ring") == 0:644 ]]
  cat >"$root/ubuntu.sources" <<SRC
Types: deb
URIs: https://archive.ubuntu.com/ubuntu/
Suites: noble noble-updates noble-security
Components: main universe
Architectures: amd64
Signed-By: $ring
SRC
  opts=(-o "Dir::Etc::sourcelist=$root/ubuntu.sources" -o Dir::Etc::sourceparts=- -o Acquire::Retries=0
        -o Acquire::https::Timeout=15 -o Acquire::https::AllowRedirect=false -o Acquire::http::AllowRedirect=false
        -o Acquire::AllowInsecureRepositories=false -o Acquire::Check-Valid-Until=true)
  sudo -n /usr/bin/timeout --kill-after=5s 85s /usr/bin/apt-get "${opts[@]}" update >"$root/apt-update.log" 2>&1
  sudo -n /usr/bin/timeout --kill-after=5s 95s /usr/bin/apt-get "${opts[@]}" -y --no-install-recommends --no-remove install "${p[@]}" >"$root/apt-install.log" 2>&1
fi
for tool in /usr/bin/qemu-img /usr/sbin/{sfdisk,blkid,debugfs,e2fsck}; do [[ -x $tool ]]; done
phase=audit
timeout --kill-after=5s 240s /usr/bin/python3 -I -B "$here/audit.py" --audit-stock-only \
  "$root/media/noble-origin.qcow2" "$root/audit"
phase=engine_acquire
timeout --kill-after=5s 70s /bin/bash "$here/acquire.sh" "$root/media" engine
phase=seal
timeout --kill-after=5s 85s /usr/bin/python3 -I -B "$here/seal_v2.py" --one-disposable-fixture-seal \
  "$root/media/docker.tgz" "$root/media/noble-origin.qcow2" "$root/seal"
