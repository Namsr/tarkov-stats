#!/bin/bash
set -Eeuo pipefail
export PATH=/usr/bin:/bin LC_ALL=C TZ=UTC
umask 077
unset http_proxy https_proxy all_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY SSH_AUTH_SOCK
phase=guard
trap 'printf "ACQUIRE_HOLD:%s\n" "$phase" >&2' ERR
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted && ${GITHUB_REPOSITORY:-} == Namsr/tarkov-stats &&
   ${GITHUB_EVENT_NAME:-} == pull_request && ${GITHUB_RUN_ATTEMPT:-} == 1 &&
   ${GITHUB_HEAD_REF:-} == dot-ci-stage4-cloud-engine-witness-v1 && ${GITHUB_BASE_REF:-} == dot-ci-systemd-base-744343a9 &&
   ${GITHUB_REF:-} =~ ^refs/pull/[0-9]+/merge$ && $(uname -m) == x86_64 ]]
[[ $(date +%F) > 2026-12-14 && $(date +%F) < 2026-12-30 ]]
[[ $# == 2 && -d $1 && ! -L $1 && $(stat -c '%u:%a' -- "$1") == "$(id -u):700" ]]
[[ $2 == noble || $2 == engine ]]
if [[ $2 == noble ]]; then here=$(dirname -- "$(realpath -e -- "$0")"); fi
cd -- "$1"
fetch() {
  local url=$1 file=$2 max=$3 secs=$4 code
  code=$(curl -q --noproxy '*' --proto '=https' --tlsv1.2 --fail --silent --connect-timeout 8 --max-time "$secs" --max-filesize "$max" --output "$file" --write-out '%{http_code}' -- "$url")
  [[ $code == 200 && -s $file && $(stat -c %s -- "$file") -le $max ]]
}
if [[ $2 == noble ]]; then
[[ -z $(ls -A) && $(df -B1 --output=avail . | tail -1) -ge 2147483648 ]]
phase=key_fetch
key=D2EB44626FDDC30B513D5BB71A5D6C4C7DB87C81
source_name=ubuntu-keyring_2023.11.28.1.tar.xz
fetch "https://archive.ubuntu.com/ubuntu/pool/main/u/ubuntu-keyring/$source_name" "$source_name" 20236 8
phase=key_source
printf '%s  %s\n' '768c8e4e417436657f149c8816b3030cfa75c101c1fae9365fa1b40f2d2ad73f' "$here/source_key.py" | sha256sum --strict -c >/dev/null 2>/dev/null
/usr/bin/python3 -I -B "$here/source_key.py" "$source_name" > source-ring.gpg 2>/dev/null
[[ -s source-ring.gpg ]]
phase=key_fingerprint
mkdir -m 700 gnupg
export GNUPGHOME="$PWD/gnupg"
gpg --no-options --batch --no-autostart --no-auto-key-retrieve --no-default-keyring \
  --keyring "$PWD/source-ring.gpg" --export "$key" > pinned.gpg 2>/dev/null
[[ -s pinned.gpg ]]
gpg --no-options --batch --no-autostart --no-auto-key-retrieve --no-default-keyring \
  --with-colons --show-keys --with-fingerprint pinned.gpg > source-key.status 2>/dev/null
awk -F: -v key="$key" '
$1=="pub" {p++; pending=1; if ($2 ~ /^[redi]$/) bad=1}
$1=="sub" {pending=0}
$1=="fpr" && pending {f++; pending=0; if ($10!=key) bad=1}
END {exit (p==1 && f==1 && !bad ? 0 : 1)}' source-key.status
phase=manifest
origin=https://cloud-images.ubuntu.com/noble/20261215
fetch "$origin/SHA256SUMS" SHA256SUMS 65536 20
fetch "$origin/SHA256SUMS.gpg" SHA256SUMS.gpg 16384 20
gpgv --status-fd 1 --keyring "$PWD/pinned.gpg" SHA256SUMS.gpg SHA256SUMS > sig.status 2>/dev/null
awk -v key="$key" '$2=="VALIDSIG" {n++; if ($3!=key || ($10!=8 && $10!=9 && $10!=10)) bad=1}
$2 ~ /^(BADSIG|ERRSIG|REVKEYSIG|EXPKEYSIG|EXPSIG|KEYEXPIRED|SIGEXPIRED|NO_PUBKEY)$/ {bad=1}
END {exit (n==1 && !bad ? 0 : 1)}' sig.status
name=noble-server-cloudimg-amd64.img
noble=8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757
awk -v n="$name" -v pin="$noble" '$2==n || $2=="*"n {count++; if ($1!=pin || NF!=2) bad=1}
END {exit (count==1 && !bad ? 0 : 1)}' SHA256SUMS
phase=noble
fetch "$origin/$name" noble-origin.qcow2 943718400 110
[[ $(stat -c %s noble-origin.qcow2) -ge 440401920 ]]
printf '%s  %s\n' "$noble" noble-origin.qcow2 | sha256sum --strict -c >/dev/null
chmod 0400 noble-origin.qcow2
printf 'ACQUIRE_NOBLE_OK_VERIFIED_BYTES_NO_VM\n'
exit 0
fi
phase=engine
noble=8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757
[[ -f noble-origin.qcow2 && ! -L noble-origin.qcow2 && ! -e docker.tgz && ! -L docker.tgz ]]
fetch https://download.docker.com/linux/static/stable/x86_64/docker-29.10.2.tgz docker.tgz 95000000 60
[[ $(stat -c %s docker.tgz) -ge 60000000 ]]
printf '%s  %s\n' "$noble" noble-origin.qcow2 6813af07af22b513006ef8c5a06ce9de8e19342274fdd300999ebd11ef5501d9 docker.tgz | sha256sum --strict -c >/dev/null
chmod 0400 noble-origin.qcow2 docker.tgz
printf 'ACQUIRE_OK_VERIFIED_BYTES_NO_VM\n'
