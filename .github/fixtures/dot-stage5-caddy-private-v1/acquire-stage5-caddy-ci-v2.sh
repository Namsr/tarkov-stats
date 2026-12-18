#!/bin/bash
set -Eeuo pipefail
umask 077
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C
unset SSH_AUTH_SOCK
phase=entry
trap 'rc=$?; printf "STAGE5_CI_HOLD:%s:%s\n" "$phase" "$rc" >&2' ERR
[[ $# == 1 && $1 == --one-draft-stage5-nicless-test ]]
[[ "${RUNNER_ENVIRONMENT:-}" == github-hosted && "${GITHUB_REPOSITORY:-}" == Namsr/tarkov-stats &&
   "${GITHUB_ACTIONS:-}" == true && "${GITHUB_EVENT_NAME:-}" == pull_request && "${GITHUB_RUN_ATTEMPT:-}" == 1 &&
   "${GITHUB_HEAD_REF:-}" == dot-ci-stage5-caddy-private-v1 &&
   "${GITHUB_BASE_REF:-}" == dot-ci-systemd-base-744343a9 && "${GITHUB_REF:-}" =~ ^refs/pull/[0-9]+/merge$ ]]
source=$(realpath -e -- "$(dirname -- "$0")")
printf '%s  %s\n' b494307a3a9ff897d087469e3c7a92b8e8742d96a6ee04565d4fee9f8c80414d "$source/stage5-qemu-offline-host-v2.sh" 9f403d07b168a97e42733349f73d44a6c08c37877c277ea3b67051e93845d6e4 "$source/stage5-three-peer-caddy-fixture-v3.py" | sha256sum --strict -c >/dev/null
root=$(mktemp -d -- /tmp/ts-stage5-media-XXXXXXXXXX)
root_identity=$(stat --format=%d:%i -- "$root")
cleanup() {
 local rc=$?
 trap - EXIT INT TERM
 cd -- /
 if [[ $root =~ ^/tmp/ts-stage5-media-[A-Za-z0-9]{10}$ && -d $root && ! -L $root &&
       $(stat --format=%d:%i -- "$root") == "$root_identity" ]]; then
   rm -rf --one-file-system -- "$root" || rc=75
 else
   rc=75
 fi
 return "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
download() {
 local url=$1 file=$2 sha=$3 max=$4 expected=$5 code
 code=$(curl -q --proto '=https' --tlsv1.2 --fail --silent --show-error --connect-timeout 8 --max-time 100 --max-filesize "$max" --output "$file" --write-out '%{http_code}' "$url")
 [[ $code == 200 && -s $file && $(stat --format=%s -- "$file") -le $max ]]
 [[ $expected == image || $(stat --format=%s -- "$file") == "$expected" ]]
 printf '%s  %s\n' "$sha" "$file" | sha256sum --strict -c >/dev/null
 chmod 0400 -- "$file"
}
phase=caddy_public_exact_download
download 'https://archive.ubuntu.com/ubuntu/pool/universe/c/caddy/caddy_2.6.2-6ubuntu0.24.04.3_amd64.deb' \
 "$root/caddy.deb" 3a71aa97c7d85ea7a285717601306bf45d6f701073875ab689e893fabf6a819c 10546700 10546700
phase=caddy_exact_member_extract
/usr/bin/python3 -I -B - "$root/caddy.deb" "$root/caddy" <<'PY'
import os,pathlib,subprocess,sys,tarfile,hashlib
source,target=map(pathlib.Path,sys.argv[1:])
members=0;total=0;found=None
with subprocess.Popen(['/usr/bin/dpkg-deb','--fsys-tarfile',str(source)],stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,env={'PATH':'/usr/bin:/bin','LC_ALL':'C'}) as p:
 try:
  with tarfile.open(fileobj=p.stdout,mode='r|') as t:
   for item in t:
    members+=1;total+=item.size
    if members>1024 or total>67108864 or len(item.name)>1024:raise ValueError('package member limits')
    if item.name!='./usr/bin/caddy':continue
    if found is not None or not item.isfile() or not 1048576<=item.size<=67108864 or item.uid!=0 or item.mode&0o7022 or not item.mode&0o111:
     raise ValueError('sole Caddy member identity')
    found=t.extractfile(item).read()
    if len(found)!=item.size or found[:5]!=b'\x7fELF\x02' or found[5]!=1 or found[18:20]!=b'\x3e\x00':
     raise ValueError('amd64 ELF')
  if p.wait(timeout=5)!=0 or found is None:raise ValueError('archive incomplete')
 except BaseException:
  p.kill();p.wait();raise
with target.open('xb') as f:
 os.fchmod(f.fileno(),0o500);f.write(found)
print('STAGE5_SIGNED_UBUNTU_CADDY_ELF',hashlib.sha256(found).hexdigest(),len(found))
PY
caddy_pin=$(sha256sum -- "$root/caddy" | cut -d' ' -f1)
caddy_bytes=$(stat --format=%s -- "$root/caddy")
phase=noble_exact_download
download 'https://cloud-images.ubuntu.com/noble/20261215/noble-server-cloudimg-amd64.img' \
 "$root/noble.qcow2" 8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757 2147483648 image
phase=signed_runner_tool_setup
sudo timeout --kill-after=5s 110s apt-get -o Acquire::Retries=0 -o Acquire::https::Timeout=15 -o Acquire::http::Timeout=15 update
sudo timeout --kill-after=5s 135s apt-get -o Acquire::Retries=0 -o Acquire::https::Timeout=15 -o Acquire::http::Timeout=15 \
 --yes --no-install-recommends install qemu-system-x86 qemu-utils cloud-image-utils
phase=offline_qemu
/usr/bin/timeout --kill-after=10s 365s /bin/bash "$source/stage5-qemu-offline-host-v2.sh" --one-offline-stage5-qemu \
 "$root/noble.qcow2" "$root/caddy" "$caddy_pin" "$caddy_bytes"
phase=cleanup
cleanup
printf 'STAGE5_CI_CADDY_NICLESS_REHEARSAL_COMPLETE\n'
