#!/bin/bash
set -Eeuo pipefail
phase=host_entry
trap 'rc=$?; printf "HOST_REHEARSAL_HOLD:%s:%s\n" "$phase" "$rc" >&2' ERR
umask 077
export PATH=/usr/bin:/bin LC_ALL=C
[[ $# == 3 && $1 == --one-disposable-netplan-rehearsal ]]
[[ "${RUNNER_ENVIRONMENT:-}" == github-hosted && "${GITHUB_REPOSITORY:-}" == Namsr/tarkov-stats ]]
[[ "${GITHUB_ACTIONS:-}" == true && "${GITHUB_EVENT_NAME:-}" == pull_request ]]
[[ "${GITHUB_BASE_REF:-}" == dot-ci-systemd-base-744343a9 && "${GITHUB_HEAD_REF:-}" == dot-ci-systemd-v4-f73c3e66 ]]
[[ "${GITHUB_REF:-}" =~ ^refs/pull/842/merge$ ]]
image=$(realpath -e -- "$2")
media=$(realpath -e -- "$3")
source=$(realpath -e -- "$(dirname -- "$0")")
for tool in qemu-system-x86_64 qemu-img cloud-localds ssh ssh-keygen curl python3; do command -v "$tool" >/dev/null; done
[[ -f "$image" && -d "$media" && -f "$source/guest-rehearsal-routes-v2.sh" ]]
printf '%s  %s\n' 8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757 "$image" | sha256sum --strict -c
printf '%s  %s\n' 2c24bdc61084ee5e2585b3b9a3689b9b1f70f0e7d23186a1ff8047b01b231fd0 "$source/guest-rehearsal-routes-v2.sh" a14eb02ced7298568ad5e5e1b40124651d382aa77aa6564b05476ee463e4a41a "$source/guest-media-SHA256SUMS" | sha256sum --strict -c
(cd "$media"; sha256sum --strict -c "$source/guest-media-SHA256SUMS")
scratch=$(mktemp -d)
vm=
witness=
stop_exact_children() {
  set +e
  [[ -z "$witness" ]] || { kill "$witness" 2>/dev/null; wait "$witness" 2>/dev/null; }
  [[ -z "$vm" ]] || { kill "$vm" 2>/dev/null; wait "$vm" 2>/dev/null; }
}
trap stop_exact_children EXIT
cd "$scratch"
ssh-keygen -q -t ed25519 -N '' -f client
ssh-keygen -q -t ed25519 -N '' -f host
printf '[127.0.0.1]:22224 %s\n' "$(cut -d' ' -f1,2 host.pub)" >known_hosts
python3 - "$source" "$media" <<'PY'
import base64,json,os,pathlib,sys
source,media=map(pathlib.Path,sys.argv[1:])
def leaf(dst, data, mode="0400"):
    return {"path":dst,"permissions":mode,"encoding":"b64","content":base64.b64encode(data).decode()}
files=[
 leaf("/var/lib/cloud/scripts/per-boot/90-netplan-rehearsal",b"""#!/bin/bash
set -Eeuo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
mkdir -p -m 0700 /mnt/netplan-media
if ! mountpoint -q /mnt/netplan-media; then
    mount --bind /var/lib/tarkov-rehearsal/media /mnt/netplan-media
    mount -o remount,bind,ro /mnt/netplan-media
fi
findmnt --noheadings -o OPTIONS --target /mnt/netplan-media | grep -Eq '(^|,)ro(,|$)'
(cd /mnt/netplan-media; sha256sum --strict -c SHA256SUMS)
printf 'tarkov-noble-netplan-synthetic-v1\\n' >/run/tarkov-netplan-disposable-guest
printf 'ready\\n' >/run/tarkov-netplan-cloud-init-ready
""","0500"),
 leaf("/usr/local/sbin/netplan-guest-rehearsal",(source/"guest-rehearsal-routes-v2.sh").read_bytes(),"0500"),
 leaf("/var/lib/tarkov-rehearsal/media/SHA256SUMS",(source/"guest-media-SHA256SUMS").read_bytes()),
]
for version in ("original","fixed"):
 for name in ("libnetplan1","netplan-generator","netplan.io","python3-netplan"):
    files.append(leaf(f"/var/lib/tarkov-rehearsal/media/{version}/{name}.deb",(media/version/f"{name}.deb").read_bytes()))
data={"users":[{"name":"ubuntu","sudo":"ALL=(ALL) NOPASSWD:ALL","lock_passwd":True,"ssh_authorized_keys":[pathlib.Path("client.pub").read_text().strip()]}],
"ssh_deletekeys":True,"ssh_genkeytypes":[],"ssh_keys":{"ed25519_private":pathlib.Path("host").read_text(),"ed25519_public":pathlib.Path("host.pub").read_text()},"ssh_pwauth":False,
"package_update":False,"package_upgrade":False,"write_files":files,
"runcmd":[["/var/lib/cloud/scripts/per-boot/90-netplan-rehearsal"]]}
pathlib.Path("user-data").write_text("#cloud-config\n"+json.dumps(data)+"\n")
pathlib.Path("meta-data").write_text("instance-id: tarkov-netplan-disposable-v1\nlocal-hostname: tarkov-netplan-lab\n")
PY
cloud-localds seed.iso user-data meta-data
qemu-img create -q -f qcow2 -F qcow2 -b "$image" overlay.qcow2
# No tap, privileges, host mount, guest egress, or listener beyond loopback.
# Keep the signed backing image and seed read-only; only the private overlay is writable.
launch_guest() {
qemu-system-x86_64 -accel tcg -m 2048 -smp 2 -display none -monitor none -serial file:serial   -nodefaults -boot order=c -drive file=overlay.qcow2,if=virtio,format=qcow2   -drive file=seed.iso,if=virtio,format=raw,readonly=on   -netdev user,id=isolated,restrict=on,hostfwd=tcp:127.0.0.1:22224-:22 -device virtio-net-pci,netdev=isolated &
vm=$!
}
ssh_lab=(ssh -F /dev/null -p 22224 -i "$scratch/client" -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o "UserKnownHostsFile=$scratch/known_hosts" -o GlobalKnownHostsFile=/dev/null -o UpdateHostKeys=no -o ConnectTimeout=3 -o ServerAliveInterval=2 -o ServerAliveCountMax=3 ubuntu@127.0.0.1)
wait_ready() {
local ready=false i
for ((i=0;i<60;i++)); do
  kill -0 "$vm"
  if "${ssh_lab[@]}" test -f /run/tarkov-netplan-cloud-init-ready >/dev/null 2>&1; then ready=true; break; fi
  sleep 3
done
[[ $ready == true ]]
}
launch_guest
wait_ready
boot_a=$("${ssh_lab[@]}" cat /proc/sys/kernel/random/boot_id)
[[ "$boot_a" =~ ^[0-9a-f-]{36}$ ]]
timeout -k 3s 180s "${ssh_lab[@]}" sudo /usr/local/sbin/netplan-guest-rehearsal prepare | grep -Fx PREPARED_OLD_PACKAGE_SET
# Take a cold, stopped-guest snapshot before changing the old package set.
"${ssh_lab[@]}" sudo /usr/bin/systemctl --no-block poweroff
for ((i=0;i<30;i++)); do
  if ! kill -0 "$vm" 2>/dev/null; then break; fi
  sleep 1
done
if kill -0 "$vm" 2>/dev/null; then exit 75; fi
wait "$vm"
vm=
cp --reflink=auto --sparse=always overlay.qcow2 cold-old.qcow2
launch_guest
wait_ready
boot_b=$("${ssh_lab[@]}" cat /proc/sys/kernel/random/boot_id)
[[ "$boot_b" =~ ^[0-9a-f-]{36}$ && "$boot_b" != "$boot_a" ]]
timeout -k 3s 180s "${ssh_lab[@]}" sudo /usr/local/sbin/netplan-guest-rehearsal prepare | grep -Fx PREPARED_OLD_PACKAGE_SET
phase=host_open_witness
timeout -k 3s 190s "${ssh_lab[@]}" 'echo WITNESS_CONNECTED; for i in $(seq 1 175); do echo alive; sleep 1; done' >witness.log &
witness=$!
for ((i=0;i<12;i++)); do
  if grep -q '^WITNESS_CONNECTED$' witness.log; then break; fi
  kill -0 "$witness"; sleep 1
done
grep -q '^WITNESS_CONNECTED$' witness.log
phase=host_guest_advance
forward=HOLD
if timeout -k 3s 155s "${ssh_lab[@]}" sudo /usr/local/sbin/netplan-guest-rehearsal advance |
   grep -Fx ADVANCED_GUEST_MANAGER_AND_NETWORK_STABLE; then
  phase=host_existing_ssh_after_advance
  after_lines=$(wc -l <witness.log)
  for ((i=0;i<6;i++)); do
    if ! kill -0 "$witness" 2>/dev/null || [[ $(wc -l <witness.log) -gt "$after_lines" ]]; then break; fi
    sleep 1
  done
  if kill -0 "$witness" 2>/dev/null &&
     [[ $(wc -l <witness.log) -gt "$after_lines" ]] &&
     "${ssh_lab[@]}" sudo systemctl is-active ssh.service systemd-networkd.service | grep -xc active | grep -Fx 2; then
    forward=PASS
  fi
fi
printf 'FORWARD_REHEARSAL:%s\n' "$forward"
phase=host_cold_restore
# Abrupt stop of this disposable guest after the forward attempt, then set aside its overlay only
# by selecting the separate old copy. This does not model mid-dpkg interruption.
kill -KILL "$vm"
if wait "$vm"; then exit 75; else [[ $? == 137 ]]; fi
vm=
wait "$witness" || true
witness=
mv -- overlay.qcow2 advanced.qcow2
cp --reflink=auto --sparse=always cold-old.qcow2 overlay.qcow2
launch_guest
wait_ready
boot_c=$("${ssh_lab[@]}" cat /proc/sys/kernel/random/boot_id)
[[ "$boot_c" =~ ^[0-9a-f-]{36}$ && "$boot_c" != "$boot_a" && "$boot_c" != "$boot_b" ]]
timeout -k 3s 30s "${ssh_lab[@]}" sudo /usr/local/sbin/netplan-guest-rehearsal check-restored |
  grep -Fx RESTORED_OLD_CONFIGURED_GUEST
printf '%s\n' COLD_DISPOSABLE_RESTORE_OK_NO_PRODUCTION
if [[ $forward != PASS ]]; then exit 75; fi
printf '%s\n' FORWARD_AND_COLD_RESTORE_BOTH_OK
