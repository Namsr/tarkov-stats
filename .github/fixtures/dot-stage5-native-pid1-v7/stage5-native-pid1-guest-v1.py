"""NIC-less cloud guest only. Fixed fixture roles; no external credentials or data."""
import base64,hashlib,hmac,json,os,pathlib,re,ssl,sqlite3,subprocess,sys,time
from contextlib import closing
from http import client as http_client
P=pathlib.Path
M=P("/run/stage5-native-media")
BASE=P("/opt/tarkovstats-native-daemons")
CONFIG=P("/etc/tarkovstats-native-daemons")
STATE=P("/var/lib/tarkovstats-native-daemons")
FENCE="/run/lock/ts-stage5-writer.lock"
RECEIPT=STATE/"first-boot"
MAINS="/etc/systemd/system"
MARK="STAGE5_NATIVE_PID1"
HOSTS=("tarkovstats.ru","www.tarkovstats.ru","tarkovstats.online","www.tarkovstats.online")
ENV={"PATH":"/usr/bin:/usr/sbin:/bin","LC_ALL":"C"}
class Hold(ValueError):pass
def need(ok,key):
 if not ok:raise Hold(key)
def call(*args,code=0,timeout=12,env=ENV):
 p=subprocess.run(args,env=env,capture_output=True,timeout=timeout)
 need(p.returncode==code,"command_status")
 return p.stdout
def sysd(*args,code=0):return call("/usr/bin/systemctl","--no-pager","--no-ask-password",*args,code=code)
def output(key):
 need(re.fullmatch(r"[a-z0-9_]+",key),"marker")
 with open("/dev/ttyS0","w",encoding="ascii") as f:f.write(MARK+":"+key+"\n");f.flush()
def pin(p):return hashlib.sha256(p.read_bytes()).hexdigest()
def write(p,val,mode=0o644):
 p=P(p)
 with p.open("xb") as f:
  os.fchmod(f.fileno(),mode)
  f.write(val.encode() if type(val)is str else val)
def install(src,dst,mode=0o644):write(dst,(M/src).read_bytes(),mode)
def poll(check,key):
 until=time.monotonic()+14
 while time.monotonic()<until:
  try:
   if check():return
  except (OSError,http_client.HTTPException):pass
  time.sleep(.15)
 raise Hold(key)
def http(port,path,host="localhost",tls=None):
 conn=(http_client.HTTPConnection("127.0.0.1",port,timeout=2) if tls is None else
       SNI(host,port,timeout=2,context=tls))
 try:
  conn.request("GET",path,headers={"Host":host,"User-Agent":"OfflineStage5Fixture"})
  r=conn.getresponse();body=r.read(131073);need(len(body)<=131072,"fixture_http_bounds")
  return r.status,body
 finally:conn.close()
class SNI(http_client.HTTPSConnection):
 # TLS validates and sends SNI for the selected public name, but transport never leaves loopback.
 def connect(self):
  import socket
  self.sock=self._context.wrap_socket(socket.create_connection(("127.0.0.1",self.port),self.timeout),server_hostname=self.host)
def mem_attrs(unit):
 b=sysd("show","-p","MainPID","-p","InvocationID","-p","ActiveState","-p","Result","-p","ExecMainStatus","-p","NRestarts",unit)
 return dict(l.split("=",1) for l in b.decode().splitlines())
def running(unit):
 a=mem_attrs(unit);return a.get("ActiveState")=="active" and a.get("MainPID","0").isdigit() and int(a["MainPID"])>0
def wrapper(name):
 return name+"@"+(BASE/"instance").read_text().strip()+".service"
def gateway():
 ctx=ssl.create_default_context(cafile=str(STATE/"fixture-trust.pem"))
 for n in HOSTS:
  st,b=http(38443,"/healthz",n,ctx)
  if n.startswith("www."):
   need(st in (200,301,302,307,308),"sni_redirect")
  else:
   need(st==200 and json.loads(b)==dict(status="ok",service="rust-api"),"caddy_rust_health")
 return ctx
def graph():
 links=json.loads(call("/usr/sbin/ip","-j","link","show"))
 need({v["ifname"] for v in links}=={"lo"} and call("/usr/sbin/ip","route","show","default")==b"","guest_nic")
 need(P("/proc/1/comm").read_text().strip()=="systemd","guest_pid1")
 call("/usr/sbin/ip","link","set","lo","up")
def mount():
 M.mkdir(mode=0o700,exist_ok=True)
 call("/usr/bin/mount","-t","ext4","-o","ro,nosuid,nodev,noload","/dev/vdc",str(M))
def startup_policy(proof):
 need(pin(M/"caddy")==proof["caddy"] and pin(M/"native.tar.gz")==proof["archive"],"media_pins")
 need(proof["revision"]=="33a40ad11995fecabb7b4cf9ad789947deea684d","revision")
def boot():
 return P("/proc/sys/kernel/random/boot_id").read_text().strip()
def phase_1(proof):
 output("began_users_and_directories")
 for n in ("web","admission","caddy","outsider"):
  call("/usr/sbin/useradd","--system","--user-group","--no-create-home","--shell","/usr/sbin/nologin","ts-stage-"+n)
 BASE.mkdir(mode=0o755)
 CONFIG.mkdir(mode=0o700)
 STATE.mkdir(mode=0o755)
 (STATE/"web").mkdir(mode=0o700)
 call("/usr/bin/chown","ts-stage-web:ts-stage-web",str(STATE/"web"))
 (STATE/"caddy").mkdir(mode=0o700)
 call("/usr/bin/chown","ts-stage-caddy:ts-stage-caddy",str(STATE/"caddy"))
 install("launch.py",BASE/"launch.py",0o644)
 inst=proof["revision"]+"."+proof["archive"]
 write(BASE/"instance",inst+"\n")
 release=BASE/inst
 release.mkdir(mode=0o755)
 (release/"bin").mkdir(mode=0o755)
 call("/usr/bin/tar","--no-same-owner","-xzf",str(M/"native.tar.gz"),"-C",str(release))
 for leaf,want in (("tarkov-backend",proof["backend"]),("tarkov-cohort-worker",proof["worker"])):
  need(pin(release/"bin"/leaf)==want,"release_elf")
 output("began_release_attest")
 r=call("/usr/bin/python3","-I","-B",str(BASE/"launch.py"),"attest",inst,str(M/"native.tar.gz"),timeout=20)
 need(json.loads(r)=={"instance":inst,"manifest":"8165ddffb2b490e2d3ec27b5e31af30ec0dda8e4284de4d0b8a5c98203c3b78f"},"project_manifest")
 write(release/"RECEIPT",r)
 output("release_attested")
 for n in ("web","admission"):
  install("tarkovstats-stage-"+n+"@.service",P(MAINS)/("tarkovstats-stage-"+n+"@.service"))
 wc=(M/"tarkovstats-stage-web@.service").read_text()
 old="ExecStart=/usr/bin/python3 -I -B /opt/tarkovstats-native-daemons/launch.py web %i"
 need(wc.count(old)==1 and wc.count("Restart=on-failure")==1,"web_shape")
 # The held flock covers a real private SQLite/WAL write, then the
 # same Python process execs the exact non-root Rust role launcher.
 write(BASE/"fixture-writer.py", r"""import os,pathlib,re,sqlite3,sys
from contextlib import closing
role,instance=sys.argv[1:]
assert role in ("old","new") and re.fullmatch(r"[a-f0-9]{40}\.[a-f0-9]{64}",instance)
state=pathlib.Path("/var/lib/tarkovstats-native-daemons/web")/"fixture-writer-ledger.db"
boot=pathlib.Path("/proc/sys/kernel/random/boot_id").read_text().strip()
with closing(sqlite3.connect(state,timeout=2)) as c,c:
 assert c.execute("PRAGMA journal_mode=WAL").fetchone()==("wal",)
 c.execute("CREATE TABLE IF NOT EXISTS transitions(boot TEXT NOT NULL,role TEXT NOT NULL)")
 c.execute("INSERT INTO transitions(boot,role) VALUES (?,?)",(boot,role))
os.execv(sys.executable,[sys.executable,"-I","-B","/opt/tarkovstats-native-daemons/launch.py","web",instance])
""")
 fence="ExecStart=/usr/bin/flock -x -n -E 73 -F "+FENCE+" /usr/bin/python3 -I -B /opt/tarkovstats-native-daemons/fixture-writer.py "
 f=wc.replace(old,fence+"old %i").replace("Restart=on-failure","Restart=on-failure\nRestartPreventExitStatus=73")
 # A fixture-only equivalent old web owner uses the very same Rust release, distinct unit identity.
 write(P(MAINS)/"tarkovstats-stage-oldweb@.service",f.replace("staging native web","fixture prior Rust web"))
 drop=P(MAINS)/"tarkovstats-stage-web@.service.d";drop.mkdir(mode=0o755)
 write(drop/"50-fixture-writer-fence.conf","[Service]\nExecStart=\n"+fence+"new %i\nRestartPreventExitStatus=73\n")
 write(P("/etc/tmpfiles.d/ts-stage5-fence.conf"),"f "+FENCE+" 0644 root root -\n")
 call("/usr/bin/systemd-tmpfiles","--create","/etc/tmpfiles.d/ts-stage5-fence.conf")
 output("fixture_boot_fence_created")
 data=STATE/"web"
 write(CONFIG/"web.env","\n".join(f"{key}={data/value}" for key,value in
      (("SQLITE_PATH","players.db"),("PROGRESSION_SQLITE_PATH","progression.db"),
       ("AVERAGE_PUBLICATION_SQLITE_PATH","cache.db"),("ADMIN_ANALYTICS_SQLITE_PATH","analytics.db")))+"\n",0o600)
 proxy_key=b"\x31"*32
 sign_key=b"\x42"*32
 tag=base64.urlsafe_b64encode(hmac.digest(proxy_key,b"tarkovstats-profile-admission-proxy-v1","sha256")).decode().rstrip("=")
 write(CONFIG/"admission.env",f"PROFILE_ADMISSION_PROXY_KEY={proxy_key.hex()}\nPROFILE_CHALLENGE_SIGNING_KEY={sign_key.hex()}\n"
       "PROFILE_CHALLENGE_HOSTS=tarkovstats.ru,www.tarkovstats.ru,tarkovstats.online,www.tarkovstats.online\n"
       "TURNSTILE_SITE_KEY=stage5-fixture-only\nTURNSTILE_SECRET_KEY=stage5-fixture-only\n",0o600)
 install("Caddyfile",CONFIG/"Caddyfile")
 # Caddy opens its own configuration; keep the two private role credential leaves root-only.
 os.chmod(CONFIG,0o711)
 install("caddy",BASE/"caddy",0o755)
 env=f"TARKOVSTATS_HOST_STAGE_PROXY_TAG={tag}\nTARKOVSTATS_HOST_STAGE_STORAGE_ROOT={STATE}/caddy\n"
 for zone,hosts in (("RU",HOSTS[:2]),("ONLINE",HOSTS[2:])):
  crt=STATE/"caddy"/(zone+".crt");key=STATE/"caddy"/(zone+".key")
  call("/usr/bin/openssl","req","-x509","-newkey","rsa:2048","-nodes","-days","1","-subj","/CN=stage5-offline",
       "-addext","subjectAltName="+",".join("DNS:"+s for s in hosts),"-out",str(crt),"-keyout",str(key))
  call("/usr/bin/chown","ts-stage-caddy:ts-stage-caddy",str(crt),str(key))
  env+=f"TARKOVSTATS_HOST_STAGE_{zone}_TLS_CERT={crt}\nTARKOVSTATS_HOST_STAGE_{zone}_TLS_KEY={key}\n"
 write(CONFIG/"caddy.env",env,0o600)
 write(STATE/"fixture-trust.pem",(STATE/"caddy/RU.crt").read_bytes()+(STATE/"caddy/ONLINE.crt").read_bytes())
 write(P(MAINS)/"stage5-synthetic-caddy.service",f"""[Service]
Type=exec
User=ts-stage-caddy
Group=ts-stage-caddy
EnvironmentFile={CONFIG}/caddy.env
Environment=HOME={STATE}/caddy
ExecStart={BASE}/caddy run --adapter caddyfile --config {CONFIG}/Caddyfile
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
ReadWritePaths={STATE}/caddy
""")
 out="table inet stage5_fixture { chain output { type filter hook output priority 0; policy accept; "
 uid=int(call("/usr/bin/id","-u","ts-stage-caddy"))
 out+=f"ip daddr 127.0.0.1 tcp dport {{ 38081, 38082 }} meta skuid != {{ 0, {uid} }} reject; }}\n}}\n"
 write(CONFIG/"fixture.nft",out)
 output("began_fixture_manager_reload")
 sysd("daemon-reload")
 output("fixture_manager_reloaded")
def rule_probe():
 output("began_fixture_nft")
 try:
  r=subprocess.run(("/usr/sbin/nft","-f",str(CONFIG/"fixture.nft")),env=ENV,capture_output=True,timeout=12)
 except subprocess.TimeoutExpired as e:
  raise Hold("fixture_nft_timeout") from e
 if r.returncode:
  d=r.stderr[:4096]
  if b"syntax error" in d: raise Hold("fixture_nft_syntax")
  if any(k in d for k in (b"netlink:",b"Operation not permitted",b"Permission denied")):
   raise Hold("fixture_nft_netlink_or_permission")
  raise Hold("fixture_nft_other")
 output("fixture_nft_applied")
 for port in (38081,38082):
  p=subprocess.run(["/usr/sbin/runuser","-u","ts-stage-outsider","--","/usr/bin/python3","-I","-B","-c",
     "import socket,sys; socket.create_connection(('127.0.0.1',int(sys.argv[1])),1)",str(port)],
     capture_output=True,timeout=3,env=ENV)
  need(p.returncode==1 and b"ConnectionRefusedError" in p.stderr,"local_non_proxy_denied")
def ledger():
 d=STATE/"web/fixture-writer-ledger.db"
 if not d.exists():return []
 with closing(sqlite3.connect(d.as_uri()+"?mode=ro",uri=True,timeout=2)) as c:
  need(c.execute("PRAGMA integrity_check").fetchall()==[("ok",)],"fixture_sqlite_integrity")
  return c.execute("SELECT boot,role FROM transitions ORDER BY rowid").fetchall()
def roundtrip():
 previous=ledger();b=boot()
 need(len(previous) in (0,3),"fixture_ledger_preimage")
 old=wrapper("tarkovstats-stage-oldweb");new=wrapper("tarkovstats-stage-web");side=wrapper("tarkovstats-stage-admission")
 output("began_old_web_and_admission")
 sysd("start",old,side);poll(lambda: http(38081,"/healthz")[0]==200,"old_rust_ready")
 output("old_web_ready")
 previous_rust=mem_attrs(old)
 poll(lambda: http(38082,"/__health")[0]==200,"real_admission_ready")
 output("native_admission_ready")
 rule_probe()
 output("outside_peer_denied")
 # Outside-caddy UID is denied; the real proxy itself still reaches both roles.
 sysd("start","stage5-synthetic-caddy.service");poll(lambda: http(38443,"/healthz",HOSTS[0],
      ssl.create_default_context(cafile=str(STATE/"fixture-trust.pem")))[0]==200,"caddy_ready")
 ctx=gateway()
 output("caddy_tls_ready")
 challenge="/__profile-check?return=%2Fplayer%2F1"
 need(http(38443,"/internal/profile-admission",HOSTS[0],ctx)[0]==404,"private_route_404")
 need(http(38443,challenge,HOSTS[0],ctx)[0]==200,"real_admission_via_caddy")
 sysd("stop",side)
 need(http(38443,challenge,HOSTS[0],ctx)[0]==502 and
      http(38443,"/healthz",HOSTS[0],ctx)[0]==200,"separate_admission_loss")
 sysd("start",side);poll(lambda: http(38443,challenge,HOSTS[0],ctx)[0]==200,"admission_restore")
 sysd("start","--no-block",new)
 poll(lambda:mem_attrs(new).get("ActiveState")=="failed","contender_refused_while_old_active")
 r=mem_attrs(new);need(r["ExecMainStatus"]=="73" and r["NRestarts"]=="0" and running(old),"explicit_fence_no_retry")
 need(http(38443,"/healthz",HOSTS[0],ctx)[0]==200 and ledger()==previous+[(b,"old")],"old_preserved")
 output("second_writer_denied")
 sysd("stop",old);need(mem_attrs(old).get("MainPID")=="0","old_stopped")
 # This guest explicitly requests a new start after the observed release, not an automatic retry.
 sysd("start",new);poll(lambda: http(38081,"/healthz")[0]==200,"native_rust_ready")
 new_rust=mem_attrs(new)
 need(running(new) and running(side) and re.fullmatch(r"[a-f0-9]{32}",new_rust["InvocationID"]) and
      new_rust["InvocationID"]!=previous_rust["InvocationID"],"native_pair")
 output("native_pair_ready")
 gateway()
 # Actual readiness path through the native proxy fails closed on web loss.
 sysd("stop",new)
 need(http(38443,"/healthz",HOSTS[0],ctx)[0]==502,"explicit_rust_loss_502")
 sysd("start",old);poll(lambda:http(38443,"/healthz",HOSTS[0],ctx)[0]==200,"old_rust_rollback")
 gateway()
 for n in ("stage5-synthetic-caddy.service",side,old):sysd("stop",n)
 need(ledger()==previous+[(b,"old"),(b,"new"),(b,"old")],"fixture_sqlite_writer_sequence")
 output("rollback_ledger_verified")
def main():
 os.umask(0o022)
 need(len(sys.argv)==2 and sys.argv[1] in ("first","second"),"launch_mode")
 output("guest_python_entered")
 graph();output("guest_pid1_and_loopback")
 mount();output("guest_media_mounted")
 proof=json.loads((M/"proof.json").read_text())
 startup_policy(proof);output("guest_media_pinned")
 if sys.argv[1]=="first":
  phase_1(proof);roundtrip()
  write(RECEIPT,boot()+"\n",0o400)
  install("stage5-native-pid1-guest-v1.py",BASE/"fixture.py",0o700)
  write(P(MAINS)/"stage5-synthetic-second-boot.service",f"""[Unit]
After=local-fs.target systemd-tmpfiles-setup.service
ConditionPathExists={RECEIPT}
[Service]
Type=oneshot
TimeoutStartSec=125
ExecStart=/usr/bin/python3 -I -B {BASE}/fixture.py second
[Install]
WantedBy=multi-user.target
""")
  sysd("enable","stage5-synthetic-second-boot.service")
  output("first_boot_rollback")
  # Finish first-instance cloud-init before cleanly powering down this disposable VM.
  call("/usr/bin/systemd-run","--no-block","--no-ask-password","--unit=stage5-fixture-first-poweroff.service",
       "--property=Type=oneshot","--property=After=cloud-final.service",
       "/usr/bin/systemctl","--no-ask-password","--no-block","poweroff")
  output("first_poweroff_queued")
 else:
  need(RECEIPT.read_text().strip()!=boot() and
       (P(FENCE).stat().st_uid,P(FENCE).stat().st_mode&0o777)==(0,0o644),"reboot_tmpfiles")
  output("second_boot_preflight")
  roundtrip()
  output("complete_real_native_caddy_systemd_rollback")
  sysd("poweroff","--no-block")
try:main()
except Exception as e:
 try:output("hold_"+(str(e) if type(e)is Hold else "runtime"))
 finally:raise SystemExit(75)
