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
boot='#!/bin/bash\nset -Eeuo pipefail\numask 022\ntrap \'rc=$?; printf "STAGE5_NATIVE_PID1:bootstrap_hold\\n" >/dev/ttyS0; exit "$rc"\' ERR\nprintf \'STAGE5_NATIVE_PID1:bootstrap_entry\\n\' >/dev/ttyS0\nmkdir -p -m 0700 /run/stage5-native-bootstrap\nmount -t ext4 -o ro,nosuid,nodev,noload /dev/vdc /run/stage5-native-bootstrap\nprintf \'STAGE5_NATIVE_PID1:bootstrap_media_mounted\\n\' >/dev/ttyS0\ninstall -m 0700 /run/stage5-native-bootstrap/stage5-native-pid1-guest-v1.py /usr/local/sbin/stage5-native-run\numount /run/stage5-native-bootstrap\nprintf \'STAGE5_NATIVE_PID1:bootstrap_handoff\\n\' >/dev/ttyS0\nexec 3>/dev/ttyS0\nrc=0\n/usr/bin/timeout --kill-after=3s 240s /usr/bin/python3 -I -B - <<\'PYBRIDGE\' >/dev/null 2>&1 || rc=$?\nimport os,sys\ndef trace(tag):\n os.write(3,(\'STAGE5_NATIVE_PID1:\'+tag+\'\\n\').encode(\'ascii\'))\npath=\'/usr/local/sbin/stage5-native-run\'\ntry:\n trace(\'bootstrap_python_entry\')\n import hashlib,stat\n with os.fdopen(os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK),\'rb\') as f:\n  s=os.fstat(f.fileno())\n  if not (stat.S_ISREG(s.st_mode) and s.st_uid==s.st_gid==0 and s.st_nlink==1 and stat.S_IMODE(s.st_mode)==0o700 and s.st_size==15275):\n   trace(\'bootstrap_hold_source_identity\');raise SystemExit(75)\n  b=f.read(15276)\n if len(b)!=15275 or hashlib.sha256(b).hexdigest()!=\'4be2e3b8e3dc890348a835b2c7f58833d6bae88d78653b4d67f18b3cce04aa11\':\n  trace(\'bootstrap_hold_source_identity\');raise SystemExit(75)\n code=compile(b,path,\'exec\')\n trace(\'bootstrap_source_verified\')\n sys.argv=[path,\'first\']\n exec(code,{\'__name__\':\'__main__\',\'__file__\':path,\'__package__\':None,\'__cached__\':None,\'__spec__\':None})\nexcept (ImportError,SyntaxError,OSError) as exc:\n trace(\'bootstrap_hold_\'+(\'import\' if isinstance(exc,ImportError) else \'syntax\' if isinstance(exc,SyntaxError) else \'os\'))\n raise SystemExit(75)\nexcept Exception:\n trace(\'bootstrap_hold_interpreter_runtime\');raise SystemExit(75)\nPYBRIDGE\nprintf \'STAGE5_NATIVE_BOOTSTRAP_RC:%s\\n\' "$rc" >/dev/ttyS0\nexit "$rc"\n'
r={"write_files":[{"path":"/usr/local/sbin/stage5-native-bootstrap","owner":"root:root","permissions":"0700","content":boot}],
   "runcmd":[["/usr/local/sbin/stage5-native-bootstrap"]]}
pathlib.Path("user-data").write_text("#cloud-config\n"+json.dumps(r)+"\n")
pathlib.Path("meta-data").write_text("instance-id: stage5-real-native-pid1-v1\nlocal-hostname: ts-stage5-native-fixture\n")
PY
cloud-localds seed.iso user-data meta-data
qemu-img create -q -f qcow2 -F qcow2 -b "$tmp/backing.qcow2" overlay.qcow2
overlay_inode=$(stat -c '%d:%i' overlay.qcow2)
deadline=$((SECONDS+630))
run_guest() {
 local remaining=$((deadline-SECONDS))
 if ((remaining>315)); then remaining=315; fi
 # The existing 4s TERM to KILL grace and 1s SECONDS rounding stay inside both budgets.
 ((remaining>5)) || return 124
 local run_seconds=$((remaining-5))
 printf 'STAGE5_NATIVE_COLD_BUDGET:%s:%s\n' "$1" "$remaining"
 timeout --foreground --kill-after=4s "$run_seconds"s qemu-system-x86_64 -accel tcg -m 3072 -smp 2  -display none -monitor none -no-reboot -serial "file:$1" -nic none -nodefaults -boot order=c  -drive file=overlay.qcow2,if=virtio,format=qcow2  -drive file=seed.iso,if=virtio,format=raw,readonly=on  -drive file=media.ext4,if=virtio,format=raw,readonly=on
}
check_guest() {
python3 -I -B - "$1" "$2" <<'PY'
import os,re,sys
required=[b"first_boot_rollback",b"second_boot_preflight",b"complete_real_native_caddy_systemd_rollback"]
progress={
 b"bootstrap_entry",b"bootstrap_media_mounted",b"bootstrap_handoff",b"bootstrap_python_entry",b"bootstrap_source_verified",b"guest_python_entered",
 b"guest_pid1_and_loopback",b"guest_media_mounted",b"guest_media_pinned",b"began_users_and_directories",
 b"began_release_attest",b"release_attested",b"fixture_boot_fence_created",b"began_fixture_manager_reload",
 b"first_poweroff_queued",b"fixture_manager_reloaded",b"began_old_web_and_admission",b"old_web_ready",b"native_admission_ready",
 b"began_fixture_nft",b"fixture_nft_applied",b"outside_peer_denied",b"caddy_tls_ready",b"second_writer_denied",b"native_pair_ready",b"rollback_ledger_verified"
}
holds={b"bootstrap_hold",b"bootstrap_hold_source_identity",b"bootstrap_hold_import",b"bootstrap_hold_syntax",b"bootstrap_hold_os",b"bootstrap_hold_interpreter_runtime"}|{b"hold_"+k for k in (
 b"accepted_marker",b"caddy_ready",b"caddy_rust_health",b"command_status",b"contender_refused_while_old_active",
 b"explicit_fence_no_retry",b"explicit_rust_loss_502",b"fixture_http_bounds",b"fixture_ledger_preimage",
 b"fixture_nft_syntax",b"fixture_nft_netlink_or_permission",b"fixture_nft_timeout",b"fixture_nft_other",
 b"fixture_sqlite_integrity",b"fixture_sqlite_writer_sequence",b"guest_nic",b"guest_pid1",b"launch_mode",
 b"local_non_proxy_denied",b"marker",b"media_pins",b"native_pair",b"native_rust_ready",b"old_preserved",
 b"old_rust_ready",b"old_rust_rollback",b"old_stopped",b"private_route_404",b"project_manifest",
 b"real_admission_ready",b"real_admission_via_caddy",b"admission_restore",b"reboot_tmpfiles",b"release_elf",
 b"revision",b"runtime",b"separate_admission_loss",b"sni_redirect",b"web_shape"
)}
phase,rc=sys.argv[1],int(sys.argv[2])
assert phase in ("first","second")
print("STAGE5_NATIVE_COLD_QEMU_RC:"+phase+":"+str(rc),flush=True)
cap=8*1024*1024
def data(name,remaining):
 if not (os.path.isfile(name) and not os.path.islink(name) and 0<os.stat(name).st_size<=remaining):
  print("STAGE5_NATIVE_SERIAL_MISSING_OR_OVER_LIMIT",flush=True);raise SystemExit(75)
 with open(name,"rb") as f:b=f.read(remaining+1)
 if len(b)>remaining:
  print("STAGE5_NATIVE_SERIAL_OVER_LIMIT",flush=True);raise SystemExit(75)
 return b
def scan(raw,emit_limit):
 terminal=[];seen=0;bad=False;rcs=[];marks=[]
 for l in raw.split(b'\n'):
  r=re.fullmatch(rb'STAGE5_NATIVE_BOOTSTRAP_RC:(0|[1-9][0-9]{0,2})\r?',l)
  if r and int(r[1])<=255:
   seen+=1
   if seen<=emit_limit:print("STAGE5_NATIVE_BOOTSTRAP_RC:"+str(int(r[1])),flush=True)
   rcs.append(int(r[1]))
   if int(r[1]):bad=True
   continue
  m=re.fullmatch(rb'STAGE5_NATIVE_PID1:([a-z0-9_]{1,80})\r?',l)
  if not m:continue
  mark=m[1]
  if mark not in progress and mark not in required and mark not in holds:continue
  seen+=1;marks.append(mark)
  if seen<=emit_limit:print('STAGE5_NATIVE_PID1:'+mark.decode(),flush=True)
  if mark in required:terminal.append(mark)
  if mark in holds:bad=True
 return terminal,seen,bad,rcs,marks
if phase=="second":
 prior=data("serial-first",cap)
 prior_seen=scan(prior,0)[1]
 remaining=cap-len(prior)
else:prior_seen=0;remaining=cap
raw=data("serial-"+phase,remaining)
proof={}
for tag,pattern in (("kernel", rb"(?m)^(?:\[[ 0-9.]+\] )?Linux version "),
                      ("pid1", rb"(?m)^.*systemd\[1\]: systemd .*running in system mode"),
                      ("cloud_init", rb"(?m)^.*Cloud-init v\..* running "),
                      ("cloud_final", rb"(?m)^.*Cloud-init v\..* finished at "),
                      ("guest_poweroff",rb"(?m)^(?:\[[ 0-9.]+\][ \t]+)?reboot: Power down\r?$")):
 proof[tag]=len(re.findall(pattern,raw))
 print("STAGE5_NATIVE_COLD_WITNESS:"+phase+":"+tag+":"+str(int(proof[tag]>0)),flush=True)
if phase=="second":
 # Fixed passive boot witnesses only. No raw lines/addresses, and never an alternative PASS.
 milestones=(
  ("init_local",rb"(?mi)^.*Cloud-init v\..* running ['\"]init-local['\"]"),
  ("init_network",rb"(?mi)^.*Cloud-init v\..* running ['\"]init['\"]"),
  ("modules_config",rb"(?mi)^.*Cloud-init v\..* running ['\"]modules:config['\"]"),
  ("modules_final",rb"(?mi)^.*Cloud-init v\..* running ['\"]modules:final['\"]"),
  ("network_wait_failed",rb"(?mi)^.*(?:Failed to start .*Wait for Network to be Configured|systemd-networkd-wait-online[^:\r\n]*:.*(?:timed out|failed))"),
  ("tmpfiles_done",rb"(?mi)^.*(?:Finished .*Create Volatile Files and Directories|systemd-tmpfiles-setup\.service: Deactivated successfully)"),
  ("multi_user_reached",rb"(?mi)^.*Reached target .*Multi-User System"),
  ("second_unit_action_seen",rb"(?mi)^.*(?:Starting|Started|Finished|Failed to start|Skipped).*stage5-synthetic-second-boot\.service"),
  ("dependency_failed",rb"(?mi)^.*Dependency failed for .*stage5-synthetic-second-boot\.service"),
 )
 for tag,pattern in milestones:
  print("STAGE5_NATIVE_COLD_SECOND_DIAG:"+tag+":"+str(int(re.search(pattern,raw) is not None)),flush=True)
terminal,seen,bad,rcs,marks=scan(raw,64-prior_seen)
if seen+prior_seen>64:
 print("STAGE5_NATIVE_TOO_MANY_MARKERS",flush=True);raise SystemExit(75)
ordered=required[:1] if phase=="first" else required[1:]
first=(rcs==[0] and marks.count(b"bootstrap_entry")==1 and marks.count(b"first_poweroff_queued")==1 and proof["cloud_final"]>0)
second=(rcs==[] and b"bootstrap_entry" not in marks and b"first_poweroff_queued" not in marks)
need=first if phase=="first" else second
if (rc!=0 or terminal!=ordered or bad or not need or marks.count(b"guest_python_entered")!=1 or
    proof["kernel"]!=1 or not proof["pid1"] or proof["guest_poweroff"]!=1):
 print("STAGE5_NATIVE_COLD_TERMINAL_NOT_PROVEN:"+phase,flush=True);raise SystemExit(75)
print("STAGE5_NATIVE_COLD_BOOT_OK:"+phase,flush=True)
PY
}
rc=0
run_guest serial-first || rc=$?
check_guest first "$rc"
[[ -f overlay.qcow2 && ! -L overlay.qcow2 && $(stat -c '%d:%i' overlay.qcow2) == "$overlay_inode" ]]
rc=0
run_guest serial-second || rc=$?
check_guest second "$rc"
clean
echo STAGE5_REAL_NATIVE_CADDY_PID1_TWO_BOOT_OK
