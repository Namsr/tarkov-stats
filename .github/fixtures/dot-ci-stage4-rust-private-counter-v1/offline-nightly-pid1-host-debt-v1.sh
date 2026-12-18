#!/bin/bash
set -Eeuo pipefail
umask 077
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C
[[ $# == 4 && $1 == --one-nicless-integrated-rust-night ]]
image=$(realpath -e -- "$2")
media=$(realpath -e -- "$3")
manifest=$4
[[ $manifest =~ ^[0-9a-f]{64}$ && -f $image && -d $media ]]
[[ $(stat --format=%s -- "$image") -le 2147483648 ]]
scratch=$(mktemp -d -- /tmp/ts-stage4-kvm-XXXXXXXXXX)
scratch_identity=$(stat --format=%d:%i -- "$scratch")
cleanup() {
 local rc=$?
 trap - EXIT INT TERM
 cd -- /
 if [[ $scratch =~ ^/tmp/ts-stage4-kvm-[A-Za-z0-9]{10}$ && -d $scratch && ! -L $scratch &&
       $(stat --format=%d:%i -- "$scratch") == "$scratch_identity" ]]; then
   rm -rf --one-file-system -- "$scratch" || rc=75
 else
   rc=75
 fi
 return "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cd -- "$scratch"
cp --reflink=auto -- "$image" backing.qcow2
chmod 0400 backing.qcow2
printf '%s  %s\n' 8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757 backing.qcow2 | sha256sum --strict -c >/dev/null
mkdir payload
python3 -I -B - "$media" "$manifest" <<'PY'
from pathlib import Path
import hashlib,os,re,sys
media=Path(sys.argv[1]);pin=sys.argv[2]; dest=Path("payload")
limits={"guest.py":16384,"held-night-writer.py":16384,"players.db":16777216,"progression.db":16777216,
        "averages.db":16777216,"cycle":128,"tarkov-backend":157286400,"tarkov-cohort-worker":67108864}
known={"guest.py":"4736adf9f5ad7809e69edd0dda1cdd5ee03a4213094aecae59de6e921a22878b",
       "held-night-writer.py":"e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23"}
def sha(raw):return hashlib.sha256(raw).hexdigest()
raw=(media/"SHA256SUMS").read_bytes()
assert len(raw)<4096 and sha(raw)==pin
pins={}
for line in raw.decode("ascii").splitlines():
 m=re.fullmatch(r"([a-f0-9]{64})  ([a-z0-9.-]{1,48})",line)
 assert m is not None
 digest,key=m.groups()
 assert key in limits and key not in pins
 pins[key]=digest
assert set(pins)==set(limits)
for k,lim in limits.items():
 p=media/k
 assert p.is_file() and not p.is_symlink() and 0<p.stat().st_size<=lim
 with p.open("rb") as f:b=f.read(lim+1)
 assert len(b)<=lim and sha(b)==pins[k] and (k not in known or sha(b)==known[k])
 with (dest/k).open("xb") as f:
  os.fchmod(f.fileno(),0o555 if k.startswith("tarkov-") else 0o444)
  f.write(b)
PY
truncate -s 320M payload.ext4
mke2fs -q -F -t ext4 -L stage4lab -d payload payload.ext4
python3 -I -B - <<'PY'
import json
from pathlib import Path
boot=r"""#!/bin/bash
set -Eeuo pipefail
umask 077
export PATH=/usr/bin:/usr/sbin:/bin LC_ALL=C
trap 'rc=$?; printf "STAGE4_GUEST_HOLD:%s\n" "$rc" >/dev/ttyS0' ERR
printf 'STAGE4_TRACE:boot_entry\n' >/dev/ttyS0
. /etc/os-release
[[ $ID == ubuntu && $VERSION_CODENAME == noble ]]
[[ $(ip -j link show | python3 -I -B -c 'import json,sys; print(",".join(x["ifname"] for x in json.load(sys.stdin)))') == lo ]]
[[ ! -e /run/ts-stage4-pid1-lab-guest && ! -e /run/ts-stage4-media ]]
mkdir -m 0700 /run/ts-stage4-media
mount -t ext4 -o ro,noload,nodev,nosuid /dev/vdc /run/ts-stage4-media
printf 'STAGE4_TRACE:boot_media_mounted\n' >/dev/ttyS0
printf 'ts-night-held-writer-pid1-lab-v2\n' >/run/ts-stage4-pid1-lab-guest
timeout --kill-after=5s 240s /usr/bin/python3 -I -B /run/ts-stage4-media/guest.py --one-integrated-nicless-night /run/ts-stage4-media |
 grep -Fx STAGE4_PID1_REAL_RUST_ALL_AND_PROFILE75_SKIPS_PUBLICATION >/dev/null
printf 'STAGE4_PID1_REAL_RUST_ALL_AND_PROFILE75_SKIPS_PUBLICATION\n' >/dev/ttyS0
"""
r={"write_files":[{"path":"/usr/local/sbin/stage4-night-lab","owner":"root:root","permissions":"0700","content":boot}],
   "runcmd":[["/usr/local/sbin/stage4-night-lab"]],
   "power_state":{"mode":"poweroff","delay":"now","timeout":250,"condition":True}}
Path("user-data").write_text("#cloud-config\n"+json.dumps(r)+"\n")
Path("meta-data").write_text("instance-id: stage4-rust-private-nicless-v1\nlocal-hostname: stage4-fixture\n")
PY
cloud-localds seed.iso user-data meta-data
qemu-img create -q -f qcow2 -F qcow2 -b "$scratch/backing.qcow2" overlay.qcow2
qrc=0
if timeout --foreground --kill-after=5s 420s qemu-system-x86_64 -accel tcg -m 2048 -smp 2 \
 -display none -monitor none -serial file:serial -nic none \
 -nodefaults -boot order=c -drive file=overlay.qcow2,if=virtio,format=qcow2 \
 -drive file=seed.iso,if=virtio,format=raw,readonly=on \
 -drive file=payload.ext4,if=virtio,format=raw,readonly=on; then
 :
else
 qrc=$?
fi
printf 'STAGE4_HOST_QEMU_RC:%s\n' "$qrc"
python3 -I -B - <<'PYTRACE'
import os,re
fixed={"boot_entry","boot_media_mounted","python_entry","units_reload","units_ready",
       "error_held_writer","error_subprocess_timeout","error_sqlite","error_fixture"}
roles={"player_index_sync","seasonal_index_sync","pve_index_sync","arena_index_sync",
       "profile_queue","leaderboard_materialize","publications"}
asserts={"disposable_marker","real_pid1","no_nic","no_routes","helper_hash","cycle","sqlite_media","fixture_no_persistent_backlog",
         "unexpected_actual_writer_failure","unique_actual_jobs","actual_committed_index_before_profiles","all_actual_index_fetches",
         "actual_five_attempts","negative_regular_search_unchanged","real_503_and_stop","old_results_unmodified",
         "actual_incomplete_profile_receipt","actual_complete_profile","positive_search_nickname_changed",
         "actual_rank_generations","changed_profile_reaches_current_regular_rank","only_wanted_publications",
         "actual_fresh_sqlite_generations","command_failed"}
fixed|={"assert_"+a for a in asserts}
fixed|={case+"_"+role+"_"+edge for case in ("all","profile75") for role in roles for edge in ("start","done")}
diag=re.compile(rb"profile_(?:child_status_[0-9]{1,3}|phase_(?:collectors|complete|parser_refresh|unclassified)|reason_(?:signal|deadline|incomplete|complete|refresh_failed|unclassified)|mode_(?:arena|regular|pve|seasonal)_(?:complete|pending)_(?:[0-9]{1,3}|x)_(?:[0-9]{1,3}|x)_(?:[0-9]{1,7}|x)_(?:[0-9]{1,7}|x)|report_missing|fresh_get_(?:yes|no))")
n=0
if os.path.isfile("serial") and os.path.getsize("serial")<=8*1024*1024:
 with open("serial","rb") as f:
  for raw in f:
   x=raw.strip()
   if x.startswith(b"STAGE4_TRACE:") and x.isascii() and (x[13:].decode("ascii") in fixed or diag.fullmatch(x[13:])):
    print(x.decode("ascii"));n+=1
   elif re.fullmatch(rb"STAGE4_GUEST_HOLD:[0-9]{1,3}",x):
    print(x.decode("ascii"));n+=1
   if n>=64:break
print("STAGE4_HOST_TRACE_COUNT:"+str(n))
PYTRACE
[[ $qrc == 0 ]]
if [[ ! -f serial || -L serial || $(stat --format=%s -- serial) -gt 8388608 ]]; then
 printf 'STAGE4_HOST_HOLD:serial_missing_or_over_limit\n'
 exit 75
fi
check_count=$(awk '{ sub(/\r$/,""); if ($0=="STAGE4_PID1_REAL_RUST_ALL_AND_PROFILE75_SKIPS_PUBLICATION") count++ } END { print count+0 }' serial)
if [[ $check_count != 1 ]]; then
 printf 'STAGE4_HOST_HOLD:missing_or_duplicate_success_marker\n'
 exit 75
fi
cleanup
printf 'STAGE4_PID1_REAL_RUST_ALL_AND_PROFILE75_SKIPS_PUBLICATION\n'
