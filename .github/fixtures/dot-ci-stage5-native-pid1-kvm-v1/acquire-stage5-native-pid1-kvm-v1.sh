#!/bin/bash
set -Eeuo pipefail
umask 077
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C
[[ $# == 1 && $1 == --one-opened-stage5-native-pid1 &&
 ${GITHUB_ACTIONS:-} == true && ${GITHUB_REPOSITORY:-} == Namsr/tarkov-stats &&
 ${GITHUB_EVENT_NAME:-} == pull_request && ${GITHUB_RUN_ATTEMPT:-} == 1 &&
 ${GITHUB_HEAD_REF:-} == dot-ci-stage5-native-pid1-kvm-v1 && ${GITHUB_BASE_REF:-} == dot-ci-systemd-base-744343a9 ]]
source=$(realpath -e "$(dirname "$0")")
repo=$(realpath -e "$source/../../..")
python3 -I -B - "$GITHUB_EVENT_PATH" <<'PY'
import json,sys
x=json.load(open(sys.argv[1]));p=x["pull_request"]
assert x["action"]=="opened" and p["draft"] is True
assert p["base"]["sha"]=="a2b014501fea27ac4389bbd23fbdce26fa52c3bf"
assert p["head"]["repo"]["full_name"]==p["base"]["repo"]["full_name"]=="Namsr/tarkov-stats"
assert p["head"]["ref"]=="dot-ci-stage5-native-pid1-kvm-v1"
PY
printf '%s  %s\n' f1b59189c82d05857478e2b04ca4f295470a952e59e4538b6116c68631f4833f "$source/stage5-kvm-host-v10.sh" 4be2e3b8e3dc890348a835b2c7f58833d6bae88d78653b4d67f18b3cce04aa11 "$source/stage5-native-pid1-guest-v1.py" \
  facaeaf7246f314e3cba98d6bcfb9a7b7079b37478240adc1a91b6e6e80a0b8e "$repo/ops/Caddyfile.rust-site-host-staging" \
  2dd9078aa7fb270b9da58170ad0c92f1ee7298cabfb5ca796cfddf6237e9ff3c "$repo/scripts/native-daemons/launch.py" \
  94561df7c66d70615d48439256e975adc9f6aad814d0ec377fab50d2550c7288 "$repo/scripts/native-daemons/tarkovstats-stage-web@.service" \
  78b96460fcf7090c4b14a1a427bcc23988263d0f2507cd3518aac9e8a33c1d4c "$repo/scripts/native-daemons/tarkovstats-stage-admission@.service" \
  7c73ae1961346143a0fc3627de8c7b17444d8b527fe67c54a0250818cf77698a "$source/stage5-kvm-preflight.sh" \
  1ab4bdbe5f8512ebba4d62acf3c81da6a67e2d67c0252ce8d8c8016e857aa0c3 "$source/stage5-kvm-preflight.c" \
  | sha256sum --strict -c >/dev/null
/usr/bin/env -i PATH=/usr/bin:/bin LC_ALL=C /usr/bin/bash "$source/stage5-kvm-preflight.sh"
root=$(mktemp -d /tmp/ts-stage5-native-ci-XXXXXXXXXX)
inode=$(stat -c '%d:%i' "$root")
phase=init
clean() {
 local rc=$?
 trap - EXIT INT TERM
 cd /
 if [[ $root =~ ^/tmp/ts-stage5-native-ci-[[:alnum:]]{10}$ && -d $root && ! -L $root && $(stat -c '%d:%i' "$root") == "$inode" ]]; then
   rm -rf --one-file-system -- "$root" || rc=75
 else rc=75; fi
 if ((rc)); then printf 'STAGE5_NATIVE_HOST_HOLD:%s:%s\n' "$phase" "$rc"; fi
 return "$rc"
}
trap clean EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir "$root/media"
download() {
 local url=$1 file=$2 pin=$3 cap=$4 status
 status=$(curl -q --proto '=https' --proto-redir '=https' --fail --silent --show-error --location \
       --max-redirs 3 --connect-timeout 12 --max-time 100 --max-filesize "$cap" --output "$file" \
       --write-out '%{http_code}' "$url" "${@:5}")
 [[ $status == 200 ]]
 printf '%s  %s\n' "$pin" "$file" | sha256sum --strict -c >/dev/null
}
phase=verified_public_release_and_noble
download 'https://github.com/caddyserver/caddy/releases/download/v2.11.2/caddy_2.11.2_linux_amd64.tar.gz' \
 "$root/caddy.tar.gz" 94391dfefe1f278ac8f387ab86162f0e88d87ff97df367f360e51e3cda3df56f 18000000
download 'https://cloud-images.ubuntu.com/noble/20261215/noble-server-cloudimg-amd64.img' \
 "$root/noble.qcow2" 8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757 2147483648
phase=artifact_read_token_gate
valid_read_token() {
 [[ -n ${1:-} && $1 != *$'\r'* && $1 != *$'\n'* ]]
}
valid_read_token "${FIXTURE_ARTIFACT_READ_TOKEN:-}"
# Use standard input for Authorization; never print or include the opaque
# credential in a child argv. No content/format/length inference.
phase=known_native_artifact_read_only
download 'https://api.github.com/repos/Namsr/tarkov-stats/actions/artifacts/17234638303/zip' \
 "$root/native.zip" 68cb312c1391b81586eb5f4eb13d1c9cb6e36803149385a7d42b86f241ff35a5 141000000 \
 --header @- <<<"Authorization: Bearer $FIXTURE_ARTIFACT_READ_TOKEN"
[[ $(stat --format=%s "$root/native.zip") == 140333550 ]]
phase=known_ui_artifact_read_only
download 'https://api.github.com/repos/Namsr/tarkov-stats/actions/artifacts/17234872088/zip' \
 "$root/ui.zip" cc99d0705d2d59cb427fcc9d1e5b6da161305952fe87fc723be2597b171cdb52 800000 \
 --header @- <<<"Authorization: Bearer $FIXTURE_ARTIFACT_READ_TOKEN"
[[ $(stat --format=%s "$root/ui.zip") == 783113 ]]
unset FIXTURE_ARTIFACT_READ_TOKEN
phase=exact_media
install -m 0444 -- "$source/stage5-native-pid1-guest-v1.py" "$root/media/stage5-native-pid1-guest-v1.py"
install -m 0444 -- "$repo/ops/Caddyfile.rust-site-host-staging" "$root/media/Caddyfile"
for leaf in launch.py tarkovstats-stage-web@.service tarkovstats-stage-admission@.service; do
 install -m 0444 -- "$repo/scripts/native-daemons/$leaf" "$root/media/$leaf"
done
python3 -I -B - "$root" <<'PY'
import gzip,hashlib,io,json,os,pathlib,re,sys,tarfile,zipfile
d=pathlib.Path(sys.argv[1]);m=d/"media"
h=lambda b:hashlib.sha256(b).hexdigest()
rev="33a40ad11995fecabb7b4cf9ad789947deea684d"
def read(t,x,low,high):
 assert x.isfile() and low<=x.size<=high
 with t.extractfile(x) as f:b=f.read(high+1)
 assert len(b)==x.size and b[:6]==b"\x7fELF\x02\x01" and b[18:20]==b"\x3e\x00"
 return b
with tarfile.open(d/"caddy.tar.gz",mode="r:gz") as t:
 rows=[x for x in t if x.name in ("caddy","./caddy")]
 assert len(rows)==1
 c=read(t,rows[0],16000000,60000000)
(m/"caddy").write_bytes(c)
need={
"rust/backend/target/release/tarkov-backend":("bin/tarkov-backend","c6c1f14724aacca42e4c4a08101cc425407a3746f3135f47c3c3fe6f00d7076d",31649272),
"rust/cohort-worker/target/release/tarkov-cohort-worker":("bin/tarkov-cohort-worker","bb0d0353f27488ba155a961489c25bf8877b42dbd657093d9cc6152173474470",3315832)}
files={"REVISION":(rev+"\n").encode()}
with zipfile.ZipFile(d/"native.zip") as z:
 assert z.namelist()==["native.tar"] and z.getinfo("native.tar").file_size==1237975040
 with z.open("native.tar") as f,tarfile.open(fileobj=f,mode="r|") as t:
  for x in t:
   if x.name not in need:continue
   n,sha,size=need.pop(x.name)
   b=read(t,x,size,size)
   assert h(b)==sha
   files[n]=b
   if not need:break
assert not need
# The native and UI archives are independently fixed official artifacts
# from the same known #854 workflow. Copy only Arena launcher-required leaves.
with zipfile.ZipFile(d/"ui.zip") as z:
 assert z.namelist()==["ui.tar"] and 0<z.getinfo("ui.tar").file_size<=32*1024*1024
 with z.open("ui.tar") as f,tarfile.open(fileobj=f,mode="r|") as t:
  root="public/_rust/arena/"
  ui={}
  for member in t:
   n=member.name
   if not n.startswith(root) or member.isdir():continue
   assert n not in ui and member.isfile() and 0<member.size<=8*1024*1024
   with t.extractfile(member) as f2:b=f2.read(8*1024*1024+1)
   assert len(b)==member.size
   ui[n]=b
assert root+"manifest.json" in ui and len(ui[root+"manifest.json"])<=65536
raw=ui[root+"manifest.json"];meta=json.loads(raw)
order=("tarkov_ui.js","tarkov_ui_bg.wasm","tarkov_ui.css")
assert meta["version"]==1 and re.fullmatch("[a-f0-9]{64}",meta["hash"]) and set(meta["files"])==set(order)
package=hashlib.sha256();files[root+"manifest.json"]=raw
for leaf in order:
 name=root+meta["hash"]+"/"+leaf
 b=ui[name];spec=meta["files"][leaf]
 assert len(b)==spec["bytes"] and h(b)==spec["sha256"]
 if leaf.endswith(".wasm"):assert b.startswith(b"\0asm\x01\0\0\0")
 package.update(leaf.encode()+b"\0"+str(len(b)).encode()+b"\0"+b)
 files[name]=b
assert package.hexdigest()==meta["hash"]
files["SHA256SUMS"]="".join(f"{h(b)}  {n}\n" for n,b in sorted(files.items())).encode()
assert h(files["SHA256SUMS"])=="8165ddffb2b490e2d3ec27b5e31af30ec0dda8e4284de4d0b8a5c98203c3b78f"

with (m/"native.tar.gz").open("xb") as f,gzip.GzipFile(filename="",fileobj=f,mode="wb",mtime=0) as g,tarfile.open(fileobj=g,mode="w",format=tarfile.GNU_FORMAT) as t:
 for name,b in sorted(files.items()):
  s=tarfile.TarInfo(name);s.mode=0o755 if name.startswith("bin/") else 0o644;s.size=len(b)
  t.addfile(s,io.BytesIO(b))
a=(m/"native.tar.gz").read_bytes()
(m/"proof.json").write_text(json.dumps(dict(caddy=h(c),archive=h(a),revision=rev,backend=h(files["bin/tarkov-backend"]),worker=h(files["bin/tarkov-cohort-worker"])),sort_keys=True)+"\n")
PY
phase=runner_tools
sudo timeout --kill-after=5s 110s apt-get -o Acquire::Retries=0 -o Acquire::https::Timeout=15 -o Acquire::http::Timeout=15 update
sudo timeout --kill-after=5s 135s apt-get -o Acquire::Retries=0 -o Acquire::https::Timeout=15 -o Acquire::http::Timeout=15 \
 --yes --no-install-recommends install qemu-system-x86 qemu-utils cloud-image-utils
phase=isolated_two_boot_vm
timeout --kill-after=5s 705s /usr/bin/bash "$source/stage5-kvm-host-v10.sh" --native-stage5-nicless "$root/media" "$root/noble.qcow2"
clean
printf 'STAGE5_NATIVE_PID1_CI_COMPLETE\n'
