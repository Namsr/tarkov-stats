"""Private synthetic VM observer. Caller alone owns verified launch/cleanup.

Spawner must use exact reviewed QEMU argv, -nic none, -serial stdio,
-monitor none, -display none, private QMP Unix short path, stdout=PIPE,
and externally bound stderr. No host reset/quit/kill path can grant success.
Keep returned PASS provisional until independent V2 receipt check.
"""
import base64, binascii, hashlib, json, os, re, selectors, socket, stat, struct, subprocess, time, types
from pathlib import Path
TERMINAL_SHA="6c471cb996804e98fa643b217e51cd61c459abe581885365f2ac927ad3173d5f"
VALIDATOR_SHA="36f1e3d547bc6e3e473496fa31245abbddfc362af339ce7837f322b9c66183fb"
CAP_ID="stage4-terminal-caps-v1"
CMD=b'{"execute":"qmp_capabilities","id":"stage4-terminal-caps-v1"}\r\n'
class Hold(ValueError):pass
def need(test):
 if not test:raise Hold()
def pinned(path,name,sha):
 fd=os.open(path,os.O_NOFOLLOW|os.O_CLOEXEC|os.O_RDONLY|os.O_NONBLOCK)
 with os.fdopen(fd,"rb") as f:
  s=os.fstat(f.fileno());need(stat.S_ISREG(s.st_mode) and s.st_nlink==1 and 0<s.st_size<=16384)
  b=f.read(16385);need(len(b)==s.st_size and hashlib.sha256(b).hexdigest()==sha)
 n=types.ModuleType(name);exec(compile(b,"<exact-private-module>","exec"),n.__dict__);return n
def identity(path,kind,mode):
 s=path.lstat();need(kind(s.st_mode) and stat.S_IMODE(s.st_mode)==mode and (s.st_uid,s.st_gid)==(os.geteuid(),os.getegid()))
 return s.st_dev,s.st_ino,s.st_uid,s.st_gid,s.st_mode
def starttime(pid):
 a=Path(f"/proc/{pid}/stat").read_text().rsplit(")",1)[1].split()
 need(re.fullmatch(r"[0-9]+",a[19]));return int(a[19])
STOCK_LINES = (
 ("bios",rb"SeaBIOS(?: \(version [ -~]{1,128}\))?"),
 ("boot_disk",rb"Booting from Hard Disk(?:\.{3})?"),
 ("disk_refused",rb"(?:No bootable device\.?|Boot failed: [ -~]{1,128})"),
 ("grub",rb"(?:GNU GRUB[ -~]{0,80}|Welcome to GRUB!?|GRUB loading[ -~]{0,80})"),
 ("kernel",rb"\[[ 0-9.]+\][ \t]+Linux version [ -~]{1,450}"),
 ("kernel_args_seen",rb"\[[ 0-9.]+\][ \t]+Kernel command line:[ -~]{1,1000}"),
 ("pid1",rb"(?:\[[ 0-9.]+\][ \t]+)?(?:Run /sbin/init as init process|systemd\[1\]: [ -~]{1,320})"),
 ("cloud_local",rb"Cloud-init v\. [ -~]{1,100} running 'init-local' at [ -~]{1,120}"),
 ("cloud_init",rb"Cloud-init v\. [ -~]{1,100} running '(?:init|modules:config)' at [ -~]{1,120}"),
 ("cloud_final",rb"Cloud-init v\. [ -~]{1,100} running 'modules:final' at [ -~]{1,120}"),
)
GUEST_PROGRESS = ("seed_bootcmd","seed_runcmd","seed_entry","seed_identity","seed_media","seed_unit",
                  "runner_entry","engine_before","engine_after","roles_before","roles_after",
                  "seed_rejected","runner_rejected","engine_rejected","roles_rejected",
                  "engine_scope_ok",
                  "engine_manifest_ok",
                  "engine_copy_begin",
                  "engine_binaries_begin",
                  "engine_copy_done",
                  "engine_hash_begin",
                  "engine_hash_done",
                  "engine_dbus_begin",
                  "engine_dbus_ref",
                  "engine_props_verified",
                  "engine_watch_ready",
                  "engine_job_enqueued",
                  "engine_job_done",
                  "engine_job_other",
                  "engine_active",
                  "engine_endpoint_ok",
                  "engine_oci_begin",
                  "engine_oci_done",
                  "engine_volume_ok",
                  "engine_created",
                  "engine_preflight_ok",
                  "engine_recorded",
                  "engine_bootstrap_hold",
                  "role_enter",
                  "role_inputs_ok",
                  "role_engine_ok",
                  "role_claim",
                  "role_containers_bound",
                  "role_intent_synced",
                  "role_old_start_before",
                  "role_old_start_after",
                  "role_old_start_elapsed3",
                  "role_old_wal_ready",
                  "role_old_stop_before",
                  "role_old_stop_after",
                  "role_terminal_ledger",
                  "role_receipt_written",
                  "role_parse_refused",
                  "role_refused",
                  "role_role_shape_error",
                  "role_slot_sqlite_error",
                  "role_os_error",
                  "engine_aa_cold",
                  "engine_aa_preloaded",
                  "engine_aa_enforced")
STOCK_PATTERNS = tuple((k,re.compile(p)) for k,p in STOCK_LINES)
PATH_UNITS={"main","local","network","config","final","net_online","net_wait","time_target","time_wait","cloud_target"}
PATH_STATES={"active","inactive","activating","deactivating","failed","reloading","maintenance","other"}
PATH_JOBS={"start","stop","reload","restart","try-restart","reload-or-start","reload-or-restart","verify-active","other"}
PATH_JOB_STATES={"waiting","running","other"}
PATH_LEAVES={"missing","exact","other","unknown"}
def path_report(value):
 try:
  need(type(value)is dict and set(value)=={"sample","elapsed_ms","units","jobs","bus_ok","prep","runcmd"})
  need(type(value["sample"])is int and 1<=value["sample"]<=5
       and type(value["elapsed_ms"])is int and 0<=value["elapsed_ms"]<=120000
       and type(value["bus_ok"])is bool and value["prep"] in PATH_LEAVES and value["runcmd"] in PATH_LEAVES)
  for key,enum in (("units",(PATH_UNITS,PATH_STATES)),("jobs",(PATH_UNITS,PATH_JOBS,PATH_JOB_STATES))):
   rows=value[key];need(type(rows)is list and len(rows)<=len(PATH_UNITS) and (value["bus_ok"] or not rows))
   for row in rows:
    need(type(row)is list and len(row)==len(enum) and all(type(k)is str and k in domain for k,domain in zip(row,enum,strict=True)))
   need(rows==sorted(rows) and len({r[0] for r in rows})==len(rows))
  return value
 except (TypeError,KeyError,ValueError):
  return None
class ReceiptTap:
 PREFIX=b"STAGE4_ROLE_RECEIPT:"
 FIXED_FAILURES={b"STAGE4_SEED_PREPARE_HOLD":"seed",b"STAGE4_SERIAL_RUNNER_HOLD":"role",
   b"STAGE4_DISPOSABLE_GUEST_BOOTSTRAP_HOLD":"bootstrap",b"STAGE4_DURABLE_ROLE_PRODUCER_HOLD":"producer"}
 def __init__(self, challenge, required):
  self.challenge=challenge.encode("ascii");self.required=required;self.partial=b"";self.raw=None;self.ready=False;self.guest_hold=None;self.stock_seen=set();self.fixture_seen=set();self.state_samples={};self.first_host_ms={}
 def mark_time(self,label,ms):
  if type(ms)is int and 0<=ms<=620000:self.first_host_ms.setdefault(label,ms)
 def ingest(self, data, T, ms=None, *, phase=None, at=None, qmp_peer_caps=False):
  rows=(self.partial+data).split(b"\n");self.partial=rows.pop();need(len(self.partial)<=T.LINE)
  for line in rows:
   need(len(line)<=T.LINE);line=line.removesuffix(b"\r")
   if len(line)<=1400:
    narrow=line.strip(b" \t")
    self.stock_seen.update(k for k,p in STOCK_PATTERNS if p.fullmatch(narrow))
   prefix=b"STAGE4_GUEST_PROGRESS:"+self.challenge+b":"
   if line.startswith(prefix):
    part=line[len(prefix):]
    for k in GUEST_PROGRESS:
     if part==k.encode("ascii"):
      self.fixture_seen.add(k)
      self.mark_time(k,ms)
      if phase is not None:
       phase.progress(k,self.challenge.decode("ascii"),at,qmp_peer_caps=qmp_peer_caps)
       if k in ("engine_rejected","runner_rejected","roles_rejected","seed_rejected","role_refused","role_parse_refused"):
        phase.refuse("guest_fixture_rejected")
      break
   path_prefix=b"STAGE4_GUEST_PATH:"+self.challenge+b":"
   if line.startswith(path_prefix) and len(line)<2200:
    try:
     raw_path=line[len(path_prefix):]
     obs=path_report(json.loads(raw_path,object_pairs_hook=T.distinct))
     if obs is not None:
      self.state_samples.setdefault(obs["sample"],obs)
      self.mark_time("probe_"+str(obs["sample"]),ms)
    except (ValueError,TypeError,RecursionError):
     pass
   if phase is not None and phase.scope is None and T.POWER.fullmatch(line):
    phase.refuse("fixture_terminal_before_handoff")
   if line.startswith(self.PREFIX):
    need(self.raw is None and not self.ready and (phase is None or phase.scope is not None))
    p=self.PREFIX+self.challenge+b":"
    need(line.startswith(p))
    raw=base64.b64decode(line[len(p):],validate=True)
    need(0<len(raw)<=8192 and base64.b64encode(raw)==line[len(p):])
    body=json.loads(raw,object_pairs_hook=T.distinct);need(type(body)is dict)
    expected=(json.dumps(body,sort_keys=True,ensure_ascii=True,separators=(",",":"),allow_nan=False)+"\n").encode()
    need(raw==expected);self.raw=raw
   elif line==T.MARK+self.challenge:
    need(not self.ready and (self.raw is not None or not self.required))
    if phase is not None:
     phase.mark_ready(self.challenge.decode("ascii"),at,qmp_peer_caps=qmp_peer_caps,exact_receipt_seen=self.raw is not None)
    self.ready=True
   elif line in self.FIXED_FAILURES and self.guest_hold is None:
    self.guest_hold=self.FIXED_FAILURES[line]

def observe(process,path,terminal_path,challenge,ready_ns,shutdown_ns,total_ns,launched_ns,cleanup_seen,*,phase_budget,require_receipt=True):
 """One already-spawned local instance. Prefer false HOLD over late drain."""
 sock=None;t=None;tap=None;stage=0;peer_pid=None;phase=None
 try:
  now=time.monotonic_ns
  need(type(process)is subprocess.Popen and process.stdout is not None and stat.S_ISFIFO(os.fstat(process.stdout.fileno()).st_mode) and callable(cleanup_seen))
  need(type(launched_ns)is int and 0<=launched_ns<=now())
  path=Path(path);need(path.is_absolute() and path.name=="qmp.sock" and len(os.fsencode(path))<108 and path.parent.resolve()==path.parent)
  parent=identity(path.parent,stat.S_ISDIR,0o700)
  T=pinned(terminal_path,"stage4_pinned_terminal",TERMINAL_SHA)
  t=T.Terminal(challenge,ready_ns,shutdown_ns,total_ns,clock=now)
  t.start=launched_ns
  need(require_receipt is True and shutdown_ns==phase_budget.TERMINAL_NS)
  phase=phase_budget.LiveClock(challenge,launched_ns,total_ns)
  tap=ReceiptTap(challenge,require_receipt)
  pid=process.pid; need(type(pid)is int and pid>1 and process.poll() is None)
  birth=starttime(pid)
  def live():
   phase.verify_time(now());t.tick();need(not t.hold and not cleanup_seen())
  def unchanged():
   need(identity(path.parent,stat.S_ISDIR,0o700)==parent and identity(path,stat.S_ISSOCK,0o700)==peer_socket)
  # QMP must appear before any app witness is eligible.
  while True:
   live();need(process.poll() is None and starttime(pid)==birth)
   try:peer_socket=identity(path,stat.S_ISSOCK,0o700)
   except FileNotFoundError:time.sleep(.005);continue
   sock=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM)
   sock.settimeout(min(.1,max(.001,(launched_ns+total_ns-now())/1e9)))
   try:sock.connect(str(path))
   except ConnectionRefusedError:sock.close();sock=None;time.sleep(.005);continue
   break
  unchanged()
  def peer():
   creds=struct.unpack("3i",sock.getsockopt(socket.SOL_SOCKET,socket.SO_PEERCRED,12))
   need(creds==(pid,os.geteuid(),os.getegid()));return creds[0]
  peer_pid=peer();need(starttime(pid)==birth)
  q=b""; qbytes=0; stage=0; sent=0; exit_recorded=False
  sock.setblocking(False)
  with selectors.DefaultSelector() as sel:
   sel.register(process.stdout,selectors.EVENT_READ,"serial")
   sel.register(sock,selectors.EVENT_READ,"qmp")
   while True:
    live()
    if not exit_recorded and process.poll() is None:unchanged();peer();need(starttime(pid)==birth)
    first="qmp" if phase.scope is None else "serial"
    for k,events in sorted(sel.select(.01),key=lambda row:row[0].data!=first):
     live()
     if k.data=="qmp" and events&selectors.EVENT_WRITE:
      sent+=sock.send(CMD[sent:])
      if sent==len(CMD):sel.modify(sock,selectors.EVENT_READ,"qmp")
     if not events&selectors.EVENT_READ:continue
     try:b=os.read(k.fd,4096)
     except BlockingIOError:continue
     if not b:
      if k.data=="qmp":need(stage==2 and not q)
      t.eof(k.data);sel.unregister(k.fileobj);continue
     if k.data=="serial":
      at=now()
      tap.ingest(b,T,(at-launched_ns)//1_000_000,phase=phase,at=at,qmp_peer_caps=stage==2)
      t.ingest("serial",b)
      if "ready" in t.evidence:need(stage==2 and phase.ready is not None)
      continue
     qbytes+=len(b);need(qbytes<=T.CAP["qmp"])
     rows=(q+b).split(b"\n");q=rows.pop();need(len(q)<=T.LINE)
     for row in rows:
      need(len(row)<=T.LINE)
      msg=json.loads(row,object_pairs_hook=T.distinct);need(type(msg)is dict)
      if stage==0:
       need(set(msg)=={"QMP"} and type(msg["QMP"])is dict)
       hello=msg["QMP"];need(type(hello.get("version"))is dict and type(hello.get("capabilities"))is list)
       stage=1;sel.modify(sock,selectors.EVENT_READ|selectors.EVENT_WRITE,"qmp")
      elif stage==1:
       need(sent==len(CMD) and msg=={"return":{},"id":CAP_ID});stage=2
      else:
       need(type(msg.get("event"))is str)
       if phase.scope is None and msg["event"] in ("SHUTDOWN","RESET"):
        phase.refuse("fixture_terminal_before_handoff")
       t.ingest("qmp",row+b"\n")
    live()
    rc=process.poll()
    if rc is not None and not exit_recorded:
     need({"ready","qmp_shutdown","kernel_powerdown"}<=t.evidence.keys())
     t.exit_seen(rc);exit_recorded=True
    if not sel.get_map() and exit_recorded:break
  answer=t.finish()
  need(not cleanup_seen() and answer["result"]=="PASS")
  guard_time=phase.verified_before_terminal(answer)
  return {"tag":"STAGE4_HOST_TERMINAL_PASS","private_receipt_bytes":tap.raw,"observer_peer_pid":peer_pid,"child_returncode":rc,"streams_closed":t.eofs==set(T.CAP),"challenge":challenge,"phase_budget":guard_time,**answer}
 except (OSError,ValueError,TypeError,KeyError,IndexError,RecursionError,binascii.Error,struct.error):
  known={"clock_regression","deadline","shutdown_deadline","duplicate_or_out_of_order",
         "stream","stream_cap","line_cap","wrong_challenge","malformed_qmp","qmp_reset","wrong_shutdown",
         "invalid_eof","process_exit","cleanup_or_timeout","incomplete","exit_before_terminal_evidence",
          "setup_deadline","app_deadline","total_deadline","fixture_handoff","app_receipt","terminal_proof","terminal_timing","fixture_terminal_before_handoff","guest_fixture_rejected"}
  ev={} if t is None else t.evidence
  return {"tag":"STAGE4_HOST_TERMINAL_HOLD","diagnostic":{
      "qmp_peer":peer_pid is not None,"qmp_caps":stage==2,
      "serial_seen":bool(t is not None and t.size["serial"]),
      "receipt_seen":bool(tap is not None and tap.raw is not None),
      "ready":"ready" in ev,"kernel_powerdown":"kernel_powerdown" in ev,
      "qmp_shutdown":"qmp_shutdown" in ev,
      "guest_hold":None if tap is None else tap.guest_hold,
      "stock_phases":[] if tap is None else sorted(tap.stock_seen),
      "fixture_phases":[] if tap is None else sorted(tap.fixture_seen),
      "state_samples":[] if tap is None else [tap.state_samples[k] for k in sorted(tap.state_samples)],
      "first_host_ms":{} if tap is None else tap.first_host_ms,
      "hold":phase.hold if phase is not None and phase.hold in known else (t.hold if t is not None and t.hold in known else "adapter_contract")}}
 finally:
  if sock is not None:sock.close()

def validate_pair(path,first,second,manifest,challenge1,challenge2,proof1,proof2):
 """Existing full-schema V2 only, materially separate from the tiny WAL fixture."""
 try:
  need(proof1["tag"]==proof2["tag"]=="STAGE4_HOST_TERMINAL_PASS")
  n=pinned(path,"stage4_exact_boot_pair_validator",VALIDATOR_SHA)
  n.validate(first,second,manifest,0,0,challenge1,challenge2)
  return "STAGE4_HOST_TWO_BOOT_PAIR_PASS"
 except (OSError,ValueError,KeyError,TypeError,RecursionError,OverflowError):
  return "STAGE4_HOST_TWO_BOOT_PAIR_HOLD"
