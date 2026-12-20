#!/bin/bash
set -Eeuo pipefail
umask 077
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C
phase=event
trap 'rc=$?; printf "STAGE5_ACQUISITION_HOLD:%s:%d\n" "$phase" "$rc"; exit "$rc"' ERR
[[ $# == 1 && $1 == --one-opened-stage5-old-unit && $EUID -ne 0 &&
   ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted &&
   ${RUNNER_ARCH:-} == X64 && ${RUNNER_OS:-} == Linux &&
   ${GITHUB_REPOSITORY:-} == Namsr/tarkov-stats &&
   ${GITHUB_EVENT_NAME:-} == pull_request && ${GITHUB_RUN_ATTEMPT:-} == 1 &&
   ${GITHUB_HEAD_REF:-} == dot-ci-stage5-old-unit-journal-v1 && ${GITHUB_BASE_REF:-} == dot-ci-systemd-base-744343a9 ]]
src=$(realpath -e "$(dirname "$0")")
root=$(realpath -e "$src/../../..")
python3 -I -B - "$GITHUB_EVENT_PATH" <<'PY'
import json,re,sys
with open(sys.argv[1]) as f: event=json.load(f)
p=event["pull_request"]
assert event["action"]=="opened" and p["draft"] is True
assert p["head"]["repo"]["full_name"]==p["base"]["repo"]["full_name"]=="Namsr/tarkov-stats"
assert p["base"]["ref"]=="dot-ci-systemd-base-744343a9"
assert p["head"]["ref"]=="dot-ci-stage5-old-unit-journal-v1"
assert p["base"]["sha"]=="a2b014501fea27ac4389bbd23fbdce26fa52c3bf"
assert re.fullmatch(r"[a-f0-9]{40}",p["head"]["sha"])
PY
phase=venue
grep -qx 'ID=ubuntu' /etc/os-release
grep -qx 'VERSION_ID="24.04"' /etc/os-release
[[ $(cat /proc/1/comm) == systemd && -S /run/systemd/private && -x /usr/lib/systemd/systemd-socket-proxyd &&
   -x /usr/sbin/ip && -x /usr/sbin/iptables-nft && -x /usr/sbin/iptables-nft-save ]]
# Probe a brand-new network namespace first, with no change to default runner networking.
sudo -n /usr/bin/timeout 12 /usr/bin/unshare --net -- /bin/sh -eu -c '
  [ "$(/usr/sbin/iptables-nft -w 2 -S INPUT)" = "-P INPUT ACCEPT" ]
  [ -z "$(/usr/sbin/ip -4 route show default)" ]
  [ -z "$(/usr/sbin/ip -6 route show default)" ]
'
phase=source_pins
printf '%s  %s\n' 9364fd85afe3e4d672b03d56ba9ec57546cc9887b4ab37f2e9b4d53d36c2205f "$src/old-unit.py" \
  2dd9078aa7fb270b9da58170ad0c92f1ee7298cabfb5ca796cfddf6237e9ff3c "$root/scripts/native-daemons/launch.py" \
  94561df7c66d70615d48439256e975adc9f6aad814d0ec377fab50d2550c7288 "$root/scripts/native-daemons/tarkovstats-stage-web@.service" \
  | sha256sum --strict -c >/dev/null
work=$(mktemp -d /tmp/ts5-direct-host-XXXXXXXXXX)
identity=$(stat -c '%d:%i' "$work")
clean() {
 local rc=$?
 trap - EXIT INT TERM
 if [[ $work =~ ^/tmp/ts5-direct-host-[[:alnum:]]{10}$ && -d $work && ! -L $work && $(stat -c '%d:%i' "$work") == "$identity" ]]; then
   rm -rf --one-file-system -- "$work" || rc=75
 else rc=75; fi
 return "$rc"
}
trap clean EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir "$work/media"
download() {
 local url=$1 file=$2 pin=$3 cap=$4 status
 shift 4
 status=$(curl -q --proto '=https' --proto-redir '=https' --noproxy '*' \
   --fail --silent --location --max-redirs 3 --connect-timeout 8 --max-time 60 \
   --max-filesize "$cap" --output "$file" --write-out '%{http_code}' "$@" "$url")
 [[ $status == 200 ]]
 printf '%s  %s\n' "$pin" "$file" | sha256sum --strict -c >/dev/null
}
phase=exact_old_reference
download 'https://raw.githubusercontent.com/Namsr/tarkov-stats/966d6a295e08d3f70cf7765387eedec22803924b/.github/fixtures/dot-ci-stage5-direct-pid1-v1/fixture.py' \
  "$work/media/reference.py" e0877aecf4a3816155cab9cb972ad0b49154b1b6e12ac5b651e09ba23a552773 25000
phase=pinned_native_artifact
token=${STAGE5_ARTIFACT_READ_TOKEN:-}
unset STAGE5_ARTIFACT_READ_TOKEN
[[ -n $token && $token != *$'\r'* && $token != *$'\n'* ]]
download 'https://api.github.com/repos/Namsr/tarkov-stats/actions/artifacts/17373195989/zip' \
  "$work/native.zip" 90eac68fcd9ed931429a7fe112dfdf56236e06e7f3bbfe22adfcaa113cd66a37 43000000 \
  --header @- <<<"Authorization: Bearer $token"
unset token
[[ $(stat --format=%s "$work/native.zip") == 42276778 ]]
phase=private_inputs
install -m 0400 -- "$src/old-unit.py" "$work/media/old-unit.py"
for leaf in launch.py tarkovstats-stage-web@.service; do
 install -m 0400 -- "$root/scripts/native-daemons/$leaf" "$work/media/$leaf"
done
python3 -I -B - "$work" <<'PY'
import hashlib,json,pathlib,shutil,sys,zipfile
p=pathlib.Path(sys.argv[1]);m=p/"media"
rev="d76dc77aa3c350be469ebfe983a3e75f9e831327"
sha="74a35fb72a127c21ff884afb881ea8aae992dd4e8725fa091f74159374a33023"
leaf="tarkovstats-"+rev+"-linux-x86_64.tar.gz"
with zipfile.ZipFile(p/"native.zip") as z:
 assert sorted(z.namelist())==sorted((leaf+".sha256",leaf,"provenance.json"))
 assert z.getinfo(leaf).file_size==42275404 and z.getinfo("provenance.json").file_size==605
 assert z.read(leaf+".sha256")==f"{sha}  {leaf}\n".encode()
 assert json.loads(z.read("provenance.json"))=={
     "applicationBase":"42840228121325c37234555e9e43e05a8bcdc63c","applicationRevision":rev,
     "applicationTree":"cd82c743c5f453c8b3126058f84cbe8474ce48a0","archiveSha256":sha,"members":45,
     "packagingToolCommit":"36812f14e5df118c1b0b4d9c63004858a006b83b",
     "packagingToolSha256":"ae94377c3ffe7c7abe31fbb06ec279e8d763dba7f6e05b51c2b70c9aa9cde653",
     "patchSha256":"7279998cfb6f12671d2aa566c923e85d426fa6546c9a5796a2a37218a8924e46",
     "scope":"isolated-build-and-package-smoke-only"}
 with z.open(leaf) as source,(m/"release.tgz").open("xb") as target:
  shutil.copyfileobj(source,target)
with (m/"release.tgz").open("rb") as f:assert hashlib.file_digest(f,"sha256").hexdigest()==sha

PY
phase=isolated_one_unit
# The fixed artifact token was already discarded; fixture receives no normal job environment.
sudo -n /usr/bin/env -i PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C \
 STAGE5_SYNTHETIC_GITHUB_JOB=ubuntu24-hosted-opened-1 \
 /usr/bin/timeout --kill-after=22s 300s /usr/bin/python3 -I -B "$work/media/old-unit.py" \
 --one-old-stage5-unit "$work/media"
