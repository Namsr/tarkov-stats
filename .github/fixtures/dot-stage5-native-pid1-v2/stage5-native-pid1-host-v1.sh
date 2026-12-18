#!/bin/bash
set -Eeuo pipefail
umask 077
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C
[[ $# == 3 && $1 == --native-stage5-nicless ]]
media=$(realpath -e "$2"); img=$(realpath -e "$3")
[[ -d $media && -f $img && $(stat -c%s "$img") -lt 2147483648 ]]
tmp=$(mktemp -d /tmp/ts-stage5-nicless-XXXXXXXXXX)
inode=$(stat -c '%d:%i' "$tmp")
clean() {
 local rc=$?
 trap - EXIT INT TERM
 cd /
 if [[ $tmp =~ ^/tmp/ts-stage5-nicless-[[:alnum:]]{10}$ && -d $tmp && ! -L $tmp && $(stat -c '%d:%i' "$tmp") == "$inode" ]]; then
   rm -rf --one-file-system -- "$tmp" || rc=75
 else rc=75; fi
 return "$rc"
}
trap clean EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cd "$tmp"
cp --reflink=auto "$img" backing.qcow2
chmod 0400 backing.qcow2
printf '%s  %s\n' 8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757 backing.qcow2 | sha256sum --strict -c >/dev/null
truncate -s 160M media.ext4
mke2fs -q -F -t ext4 -L stage5native -d "$media" media.ext4
python3 -I -B - <<'PY'
import json,pathlib
boot="""#!/bin/bash
set -Eeuo pipefail
umask 022
mkdir -p -m 0700 /run/stage5-native-bootstrap
mount -t ext4 -o ro,nosuid,nodev,noload /dev/vdc /run/stage5-native-bootstrap
install -m 0700 /run/stage5-native-bootstrap/stage5-native-pid1-guest-v1.py /usr/local/sbin/stage5-native-run
umount /run/stage5-native-bootstrap
exec /usr/bin/python3 -I -B /usr/local/sbin/stage5-native-run first
"""
r={"write_files":[{"path":"/usr/local/sbin/stage5-native-bootstrap","owner":"root:root","permissions":"0700","content":boot}],
   "runcmd":[["/usr/local/sbin/stage5-native-bootstrap"]]}
pathlib.Path("user-data").write_text("#cloud-config\n"+json.dumps(r)+"\n")
pathlib.Path("meta-data").write_text("instance-id: stage5-real-native-pid1-v1\nlocal-hostname: ts-stage5-native-fixture\n")
PY
cloud-localds seed.iso user-data meta-data
qemu-img create -q -f qcow2 -F qcow2 -b "$tmp/backing.qcow2" overlay.qcow2
set +e
timeout --foreground --kill-after=4s 445s qemu-system-x86_64 -accel tcg -m 3072 -smp 2  -display none -monitor none -serial file:serial -nic none -nodefaults -boot order=c  -drive file=overlay.qcow2,if=virtio,format=qcow2  -drive file=seed.iso,if=virtio,format=raw,readonly=on  -drive file=media.ext4,if=virtio,format=raw,readonly=on
rc=$?
set -e
python3 -I -B - "$rc" <<'PY'
import os,re,sys
required=[b"first_boot_rollback",b"second_boot_preflight",b"complete_real_native_caddy_systemd_rollback"]
assert os.path.isfile("serial") and not os.path.islink("serial") and 0<os.stat("serial").st_size<=8*1024*1024
with open("serial","rb") as f:raw=f.read(8*1024*1024+1)
assert len(raw)<=8*1024*1024
marks=[]
for l in raw.split(b'\n'):
 m=re.fullmatch(rb'STAGE5_NATIVE_PID1:([a-z0-9_]{1,80})\r?',l)
 if m:
  assert len(marks)<16
  marks.append(m[1]); print('STAGE5_NATIVE_PID1:'+m[1].decode())
assert int(sys.argv[1])==0 and marks==required
PY
clean
echo STAGE5_REAL_NATIVE_CADDY_PID1_TWO_BOOT_OK
