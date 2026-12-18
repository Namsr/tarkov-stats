#!/bin/bash
# Source-only fixture host. A separately attested Caddy ELF is required.
set -Eeuo pipefail
umask 077
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C
[[ $# == 5 && $1 == --one-offline-stage5-qemu ]]
image=$(realpath -e -- "$2")
proxy=$(realpath -e -- "$3")
digest=$4
expected_bytes=$5
[[ $digest =~ ^[0-9a-f]{64}$ && $expected_bytes =~ ^[1-9][0-9]{0,8}$ ]]
(( expected_bytes >= 1048576 && expected_bytes <= 67108864 ))
source_dir=$(realpath -e -- "$(dirname -- "$0")")
fixture=$source_dir/stage5-three-peer-caddy-fixture-v3.py
for tool in cloud-localds mke2fs qemu-img qemu-system-x86_64 timeout; do command -v "$tool" >/dev/null; done
[[ -f $image && -f $proxy && -f $fixture ]]
[[ $(stat --format=%s -- "$image") -le 2147483648 && $(stat --format=%s -- "$proxy") == "$expected_bytes" ]]
printf '%s  %s\n' 8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757 "$image" "$digest" "$proxy" 9f403d07b168a97e42733349f73d44a6c08c37877c277ea3b67051e93845d6e4 "$fixture" | sha256sum --strict -c >/dev/null
# Invoke the whole carrier under a separate 365-second process-group timeout.
scratch=$(mktemp -d -- /tmp/ts-stage5-lab-XXXXXXXXXX)
scratch_identity=$(stat --format=%d:%i -- "$scratch")
stage_clean() {
 local rc=$?
 trap - EXIT INT TERM
 cd -- /
 if [[ $scratch =~ ^/tmp/ts-stage5-lab-[A-Za-z0-9]{10}$ && -d $scratch && ! -L $scratch &&
       $(stat --format=%d:%i -- "$scratch") == "$scratch_identity" ]]; then
   rm -rf --one-file-system -- "$scratch" || rc=75
 else
   rc=75
 fi
 return "$rc"
}
trap stage_clean EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cd -- "$scratch"
cp --reflink=auto -- "$image" backing.qcow2
chmod 0400 backing.qcow2
mkdir payload
install -m 0555 -- "$proxy" payload/caddy
install -m 0444 -- "$fixture" payload/fixture.py
printf '%s  %s\n' 8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757 backing.qcow2 "$digest" payload/caddy 9f403d07b168a97e42733349f73d44a6c08c37877c277ea3b67051e93845d6e4 payload/fixture.py | sha256sum --strict -c >/dev/null
truncate -s 96M payload.ext4
mke2fs -q -F -t ext4 -L stage5lab -d payload payload.ext4
[[ $(stat --format=%s -- payload.ext4) == 100663296 ]]
python3 -I -B - "$digest" <<'PY'
import json,sys
from pathlib import Path
boot=r"""#!/bin/bash
set -Eeuo pipefail
umask 077
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C
trap 'rc=$?; printf "STAGE5_QEMU_GUEST_HOLD:%s\n" "$rc" >/dev/ttyS0' ERR
. /etc/os-release
[[ $ID == ubuntu && $VERSION_CODENAME == noble ]]
[[ $(ip -j link show | python3 -I -B -c 'import json,sys; print(",".join(x["ifname"] for x in json.load(sys.stdin)))') == lo ]]
[[ ! -e /run/stage5-lab-media ]]
mkdir -m 0700 /run/stage5-lab-media
mount -t ext4 -o ro,noload,nodev,nosuid /dev/vdc /run/stage5-lab-media
for tool in nft ip nsenter unshare openssl; do command -v "$tool" >/dev/null; done
outer=$(readlink /proc/self/ns/net)
timeout --kill-after=3s 100s unshare --net /usr/bin/python3 -I -B /run/stage5-lab-media/fixture.py --one-disposable-stage5-fixture /run/stage5-lab-media/caddy DIGEST "$outer" | grep -Fx STAGE5_LAB_PASS\ isolated_bridge_caddy_tls_admission_denied_peer_egress_only_two_dials_502_old_route_recovered >/dev/null
printf 'STAGE5_QEMU_NO_NIC_SYNTHETIC_PROOF_OK\n' >/dev/ttyS0
""".replace("DIGEST",sys.argv[1])
r={"write_files":[{"path":"/usr/local/sbin/stage5-lab-fixture","owner":"root:root","permissions":"0700","content":boot}],
   "runcmd":[["/usr/local/sbin/stage5-lab-fixture"]],
   "power_state":{"mode":"poweroff","delay":"now","timeout":120,"condition":True}}
Path("user-data").write_text("#cloud-config\n"+json.dumps(r)+"\n")
Path("meta-data").write_text("instance-id: stage5-caddy-private-nicless-v1\nlocal-hostname: stage5-lab\n")
PY
cloud-localds seed.iso user-data meta-data
qemu-img create -q -f qcow2 -F qcow2 -b "$scratch/backing.qcow2" overlay.qcow2
timeout --kill-after=4s 315s qemu-system-x86_64 -accel tcg -m 2048 -smp 2 \
 -display none -monitor none -serial file:serial -nic none \
 -nodefaults -boot order=c -drive file=overlay.qcow2,if=virtio,format=qcow2 \
 -drive file=seed.iso,if=virtio,format=raw,readonly=on \
 -drive file=payload.ext4,if=virtio,format=raw,readonly=on
check_count=$(tr -d '\r' < serial | grep -Fxc STAGE5_QEMU_NO_NIC_SYNTHETIC_PROOF_OK)
[[ $check_count == 1 ]]
stage_clean
printf 'STAGE5_QEMU_NO_NIC_SYNTHETIC_PROOF_OK\n'
