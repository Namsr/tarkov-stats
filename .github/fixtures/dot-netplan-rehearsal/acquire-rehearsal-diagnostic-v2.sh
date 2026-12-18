#!/bin/bash
set -Eeuo pipefail
umask 077
export PATH=/usr/bin:/bin LC_ALL=C
[[ $# == 1 && $1 == --one-draft-netplan-rehearsal ]]
[[ "${RUNNER_ENVIRONMENT:-}" == github-hosted && "${GITHUB_REPOSITORY:-}" == Namsr/tarkov-stats ]]
[[ "${GITHUB_ACTIONS:-}" == true && "${GITHUB_EVENT_NAME:-}" == pull_request
   && "${GITHUB_REF:-}" == refs/pull/842/merge
   && "${GITHUB_HEAD_REF:-}" == dot-ci-systemd-v4-f73c3e66 && "${GITHUB_BASE_REF:-}" == dot-ci-systemd-base-744343a9 ]]
# All downloads are on the disposable host before the guest starts.
# HTTPS restricts transport; exact SHA-256 pins derive from signed Ubuntu indexes.
source=$(realpath -e "$(dirname "$0")")
root=$(mktemp -d)
mkdir "$root/original" "$root/fixed"
download() {
  local url=$1 file=$2 sha=$3 size=$4
  curl --proto '=https' --tlsv1.2 -fsS --connect-timeout 8 --max-time 180 --output "$file" "$url"
  [[ $size == image || $(wc -c <"$file") == "$size" ]]
  printf '%s  %s\n' "$sha" "$file" | sha256sum --strict -c
}
A=https://archive.ubuntu.com/ubuntu
download "$A/pool/main/n/netplan.io/libnetplan1_1.0-2ubuntu1.2_amd64.deb" "$root/original/libnetplan1.deb" c47b64be6e69d9e7e191a1022b7e9f775d26de2db79a32f90e6b137b61daeb29 124042
download "$A/pool/main/n/netplan.io/netplan-generator_1.0-2ubuntu1.2_amd64.deb" "$root/original/netplan-generator.deb" 636dbaf252751231c6d1799138c8c440930334e72cd3b1222f9b2ed3ce0157c7 59528
download "$A/pool/main/n/netplan.io/netplan.io_1.0-2ubuntu1.2_amd64.deb" "$root/original/netplan.io.deb" 1e86bf05330f92b2f8425ca7de7d31a4146f77268cfe5435147e3c55970c5451 65900
download "$A/pool/main/n/netplan.io/python3-netplan_1.0-2ubuntu1.2_amd64.deb" "$root/original/python3-netplan.deb" 7261dac9346e9cf294a44543719137d5d4216c87cc30a71506304dc0b21cdef0 22504
download "$A/pool/main/n/netplan.io/libnetplan1_1.1.2-8ubuntu1~24.04.3_amd64.deb" "$root/fixed/libnetplan1.deb" bd089ac3bb276e6a2897d48cf929a4a635c3d9f7e0c9164869ba0e8d6bf3e091 133320
download "$A/pool/main/n/netplan.io/netplan-generator_1.1.2-8ubuntu1~24.04.3_amd64.deb" "$root/fixed/netplan-generator.deb" 81895542a8d4e527c4faa6234a16f60c0cd102357a0b69fea10ee95907511bf7 61182
download "$A/pool/main/n/netplan.io/netplan.io_1.1.2-8ubuntu1~24.04.3_amd64.deb" "$root/fixed/netplan.io.deb" e390b66584704aff3596094994186c684474a148d876694337af39634664cbaf 69706
download "$A/pool/main/n/netplan.io/python3-netplan_1.1.2-8ubuntu1~24.04.3_amd64.deb" "$root/fixed/python3-netplan.deb" 6c188dcf4291e1d5b1c4b87beb4b1be40df4f369726e035fd84269b56d7564d0 24256
download 'https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img' "$root/noble.qcow2" 8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757 image
# Hosted Ubuntu uses its standard signed APT repositories. Never upgrade the runner.
sudo apt-get -o Acquire::Retries=0 -o Acquire::https::Timeout=15 -o Acquire::http::Timeout=15 update
sudo apt-get -o Acquire::Retries=0 -o Acquire::https::Timeout=15 -o Acquire::http::Timeout=15 --yes --no-install-recommends install qemu-system-x86 qemu-utils cloud-image-utils
qemu-system-x86_64 --version | sed -n '1p'
dpkg-query -W qemu-system-x86 qemu-utils cloud-image-utils
exec /usr/bin/timeout --kill-after=10s 850s /bin/bash "$source/host-rehearsal-diagnostic-v2.sh" --one-disposable-netplan-rehearsal "$root/noble.qcow2" "$root"
