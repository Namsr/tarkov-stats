"""Private disposable Noble guest. Never call on host or production.
Read-only mounted media /mnt/stage4-disposable-media supplied by trusted
NIC-less launcher. Outer frozen bundle authenticates this script, unit and
NoCloud seed. No auto retry after partial first provisioning. Role execution
and Final are separate. The genuine guest still needs review and proof.
"""
import hashlib,json,os,re,stat,subprocess,sys,types,uuid
from pathlib import Path
ROOT=Path("/opt/stage4-disposable-cold-v2")
RUN=Path("/run/stage4-disposable-cold-v2")
STATE=Path("/var/lib/stage4-disposable-cold-v2")
MEDIA=Path("/mnt/stage4-disposable-media")
UNIT="stage4-disposable-engine-v1.service"
PRE="8defabb6eadbc6f5181434a7e92af8b31f4171f4476d1b0dbdc9fe1d1dbeff70"
ASSETS=(('preflight_v2.py', 9212, '8defabb6eadbc6f5181434a7e92af8b31f4171f4476d1b0dbdc9fe1d1dbeff70'), ('role_v1.py', 15707, '5f1d74f7afdc00c1ac9e5d61d33a65afe3be57c3bef34bde5f4985c9c7a4b7ba'), ('validator_wal_v1.py', 3026, '0d0bf837306224b36af6c2c1cb45eb2afa869e116974fff34e6151eb598a4354'), ('power_gate_wal_v1.py', 5648, '8bb2e4131331c15c97d513019e693c94f01d66facc7f7c5a13aa6cfbf880ce19'))
VOL="stage4-disposable-data-fixture-v1"
DAEMON_PATH=str(ROOT/"bin")+":/usr/bin:/bin:/usr/sbin"
DOCKER=(str(ROOT/"bin/docker"),"--host","unix://"+str(RUN/"docker.sock"))
START=("/usr/bin/systemctl","--no-ask-password","start",UNIT)
ENGINE_FLAGS=("--host=unix://"+str(RUN/"docker.sock"),"--group=root",
 "--data-root="+str(STATE/"engine"),"--exec-root="+str(RUN/"exec"),
 "--pidfile="+str(RUN/"dockerd.pid"),"--bridge=none","--iptables=false","--ip6tables=false",
 "--ip-forward=false","--ip-masq=false","--userland-proxy=false","--exec-opt=native.cgroupdriver=systemd")
TRACE=set(["engine_scope_ok","engine_manifest_ok","engine_copy_begin","engine_binaries_begin","engine_copy_done","engine_hash_begin","engine_hash_done","engine_dbus_begin","engine_dbus_ref","engine_props_verified","engine_watch_ready","engine_job_enqueued","engine_job_done","engine_job_other","engine_active","engine_endpoint_ok","engine_oci_begin","engine_oci_done","engine_volume_ok","engine_created","engine_preflight_ok","engine_recorded","engine_bootstrap_hold","engine_aa_cold","engine_aa_preloaded","engine_aa_enforced"])
def trace(challenge,phase):
    # Scope/time and diagnostic witness only; never application readiness or power control.
    if phase not in TRACE or not re.fullmatch(r"[a-f0-9]{64}",challenge):
        return
    try:
        if os.geteuid()!=0 or Path("/sys/class/dmi/id/product_name").read_bytes() != b"Stage4-WAL-Disposable-v1\n":
            return
        fd=os.open("/dev/ttyS0",os.O_NOFOLLOW|os.O_WRONLY|os.O_NOCTTY|os.O_NONBLOCK|os.O_CLOEXEC)
        try:
            s=os.fstat(fd)
            if stat.S_ISCHR(s.st_mode) and (os.major(s.st_rdev),os.minor(s.st_rdev),s.st_uid)==(4,64,0):
                os.write(fd,("STAGE4_GUEST_PROGRESS:"+challenge+":"+phase+"\n").encode("ascii"))
        finally:
            os.close(fd)
    except OSError:
        pass

def need(test):
 if not test:raise ValueError("fixture boundary")
def pin(s):
 return type(s)is str and bool(re.fullmatch(r"[a-f0-9]{64}",s)) and s!="0"*64
def plan(ordinal):
 need(type(ordinal)is int and ordinal in (1,2))
 if ordinal==2:return ()
 def create(role):
  return (*DOCKER,"create","--pull=never","--network=none","--restart=no",
          "--user=1001:1001","--name=stage4-disposable-"+role+"-fixture-v1",
          "--mount=type=volume,source="+VOL+",target=/data,volume-nocopy",
          "stage4-disposable-"+role+":fixture-v1")
 return ((*DOCKER,"image","load","--input",str(ROOT/"stage4-disposable-slots.oci.tar")),
         (*DOCKER,"volume","create","--driver=local",VOL),create("old"),create("new"))
def canon(q):return (json.dumps(q,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()
def read(path,mode,cap):
 need(all(stat.S_ISDIR((s:=a.lstat()).st_mode) and s.st_uid==s.st_gid==0 and not s.st_mode&0o022 for a in path.parents))
 with os.fdopen(os.open(path,os.O_NOFOLLOW|os.O_RDONLY|os.O_NONBLOCK|os.O_CLOEXEC),"rb") as f:
  s=os.fstat(f.fileno());need(stat.S_ISREG(s.st_mode) and s.st_uid==s.st_gid==0 and s.st_nlink==1 and stat.S_IMODE(s.st_mode)==mode and 0<s.st_size<=cap)
  b=f.read(cap+1);need(len(b)==s.st_size and os.fstat(f.fileno()).st_ctime_ns==s.st_ctime_ns==path.lstat().st_ctime_ns)
  return b
def jsonfile(path,mode,cap):
 b=read(path,mode,cap);q=json.loads(b);need(type(q)is dict and canon(q)==b);return q
def put(path,val):
 fd=os.open(path,os.O_NOFOLLOW|os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_CLOEXEC,0o400)
 with os.fdopen(fd,"wb") as w:w.write(canon(val));w.flush();os.fsync(w.fileno())
 d=os.open(path.parent,os.O_NOFOLLOW|os.O_DIRECTORY|os.O_RDONLY|os.O_CLOEXEC)
 try:os.fsync(d)
 finally:os.close(d)
def empty_dir(path):
 path.mkdir(mode=0o700)
def same_dir(path,mode):
 s=path.lstat();need(stat.S_ISDIR(s.st_mode) and s.st_uid==s.st_gid==0 and stat.S_IMODE(s.st_mode)==mode)
def copy(source,target,digest,size,mode):
 need(pin(digest) and type(size)is int and 0<size<=192*1024**2)
 with os.fdopen(os.open(source,os.O_NOFOLLOW|os.O_RDONLY|os.O_CLOEXEC|os.O_NONBLOCK),"rb") as f:
  s=os.fstat(f.fileno());need(stat.S_ISREG(s.st_mode) and s.st_size==size and s.st_uid==s.st_gid==0 and s.st_nlink==1 and not s.st_mode&0o022)
  with os.fdopen(os.open(target,os.O_NOFOLLOW|os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_CLOEXEC,mode),"wb") as g:
   h=hashlib.sha256();left=size
   while left:
    b=f.read(min(left,1048576));need(bool(b));h.update(b);g.write(b);left-=len(b)
   need(f.read(1)==b"" and h.hexdigest()==digest)
   g.flush();os.fsync(g.fileno())
def call(argv,secs=15):
 # Commands have explicitly narrow output. Don't capture unbounded daemon logs.
 r=subprocess.run(argv,stdin=subprocess.DEVNULL,stderr=subprocess.DEVNULL,stdout=subprocess.DEVNULL,
                  env={"PATH":str(ROOT/"bin")+":/usr/bin:/bin","LANG":"C","HOME":str(RUN),"DOCKER_CONFIG":str(RUN/"empty-config")},timeout=secs)
 need(r.returncode==0)
def check_start(value):
 need(type(value)is list and len(value)==1)
 row=value[0]
 exe=str(ROOT/"bin/dockerd")
 flags=["--config-file="+str(ROOT/"daemon.json"),*ENGINE_FLAGS]
 need(type(row)is list and len(row)==10 and row[:3]==[exe,[exe,*flags],[]])
def effective_start(mark=lambda _:None):
 import time
 modules={}
 for name,sha in (("held_fixture_bus", "e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23"),("held_engine","c314ce0e5f1995564e9c5598880e9b1e824ba96dd8ea256cf885a5681ac8ea91")):
  body=read(MEDIA/(name+".py"),0o400,16384);need(hashlib.sha256(body).hexdigest()==sha)
  m=types.ModuleType(name);exec(compile(body,"<fixed-synthetic-engine-bus>","exec"),m.__dict__);modules[name]=m
 busmod=modules["held_fixture_bus"];held=modules["held_engine"]
 def exact(bus,obj):
  def prop(iface,key,sig):
   g,k,s=(x.encode("ascii") for x in (iface,key,sig))
   if s.startswith(b"a"):return held.compound(bus,obj,g,k,s)
   v=bus.prop(obj,g,k,s)
   return v.decode("ascii") if s==b"s" else bool(v) if s==b"b" else v
  for key,sig,val in (("Id","s",UNIT),("FragmentPath","s","/etc/systemd/system/"+UNIT),
                      ("NeedDaemonReload","b",False),("DropInPaths","as",[]),
                      ("LoadState","s","loaded"),("ActiveState","s","inactive")):
   need(prop("Unit",key,sig)==val)
  for key,sig,val in (("Type","s","notify"),("Restart","s","no"),("User","s","root"),
                       ("Group","s","root"),("MainPID","u",0),("Environment","as",["PATH="+DAEMON_PATH]),
                       ("EnvironmentFiles","a(sb)",[]),("PassEnvironment","as",[])):
   need(prop("Service",key,sig)==val)
  for hook in ("ExecCondition","ExecStartPre","ExecStartPost","ExecReload","ExecStop","ExecStopPost"):
   need(prop("Service",hook+"Ex","a(sasasttttuii)")==[])
  check_start(prop("Service","ExecStartEx","a(sasasttttuii)"))
 try:held.start(busmod.Bus(),UNIT.encode("ascii"),exact,time.monotonic_ns()+20_000_000_000,mark=mark)
 except busmod.WitnessHold:raise ValueError("held engine start refused") from None

def aa_profile_enforced():
 with open("/sys/kernel/security/apparmor/profiles","rb") as f:raw=f.read(262145)
 need(len(raw)<=262144)
 tags=[x for x in raw.splitlines() if x.startswith(b"docker-default (")]
 need(len(tags)<=1 and (not tags or tags[0]==b"docker-default (enforce)"))
 return bool(tags)

def strict_aa_before_engine(n,mark):
 import shutil
 with open("/sys/module/apparmor/parameters/enabled","rb") as f:need(f.read(16)==b"Y\n")
 parser=Path("/usr/sbin/apparmor_parser")
 st=n.guard(parser,stat.S_ISREG)
 need(st.st_nlink==1 and stat.S_IMODE(st.st_mode)==0o755 and 0<st.st_size<=16*1024*1024)
 need(shutil.which("apparmor_parser",path=DAEMON_PATH.rsplit(":",1)[0]) is None)
 need(shutil.which("apparmor_parser",path=DAEMON_PATH)==str(parser))
 mark("engine_aa_preloaded" if aa_profile_enforced() else "engine_aa_cold")

def main(ordinal,manifest,challenge,disk):
 os.umask(0o077)
 need(os.geteuid()==0 and os.getegid()==0 and all(pin(x) for x in (manifest,challenge,disk)))
 need(Path("/proc/1/comm").read_text().strip()=="systemd")
 q=dict(l.split("=",1) for l in Path("/usr/lib/os-release").read_text().splitlines() if "=" in l)
 need(q["ID"].strip('"')=="ubuntu" and q["VERSION_CODENAME"].strip('"')=="noble")
 need([x.partition(":")[0].strip() for x in Path("/proc/net/dev").read_text().splitlines()[2:]]==["lo"])
 need(len(Path("/proc/net/route").read_text().splitlines())==1)
 need(Path("/var/lib/cloud/data/instance-id").read_text().strip()==f"iid-stage4-fixture-{ordinal}-{challenge[:24]}")
 rows=[l.split() for l in Path("/proc/self/mountinfo").read_text().splitlines()]
 mounted=[x for x in rows if x[4]==str(MEDIA)]
 need(len(mounted)==1 and "ro" in mounted[0][5].split(",") and mounted[0][mounted[0].index("-")+1]=="ext4")
 same_dir(MEDIA,0o700)
 mark=lambda phase:trace(challenge,phase)
 mark("engine_scope_ok")
 boot=Path("/proc/sys/kernel/random/boot_id").read_text().strip();need(str(uuid.UUID(boot))==boot and uuid.UUID(boot).version==4)
 pre=read(MEDIA/"preflight_v2.py",0o400,16384);need(hashlib.sha256(pre).hexdigest()==PRE)
 n=types.ModuleType("fixed_guest_preflight");exec(compile(pre,"<fixed-guest-preflight>","exec"),n.__dict__)
 mb=read(MEDIA/"manifest.json",0o400,16384);need(hashlib.sha256(mb).hexdigest()==manifest)
 m=json.loads(mb)
 need(set(m["engine"]["files"])==n.BIN and m["engine"]["source"]["sha256"]==n.VENDOR)
 mark("engine_manifest_ok")
 marker=STATE/"first-bootstrap.json"
 mark("engine_copy_begin")
 if ordinal==1:
  empty_dir(ROOT);empty_dir(ROOT/"bin");empty_dir(STATE);empty_dir(STATE/"role-proof")
  lock=STATE/"role-proof/producer.lock"
  fd=os.open(lock,os.O_NOFOLLOW|os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_CLOEXEC,0o400)
  try:os.fsync(fd)
  finally:os.close(fd)
  fd=os.open(lock.parent,os.O_NOFOLLOW|os.O_DIRECTORY|os.O_RDONLY|os.O_CLOEXEC)
  try:os.fsync(fd)
  finally:os.close(fd)
  for asset,size,sha in ASSETS:copy(MEDIA/asset,ROOT/asset,sha,size,0o400)
  copy(MEDIA/"manifest.json",ROOT/"manifest.json",manifest,len(mb),0o400)
  copy(MEDIA/"daemon.json",ROOT/"daemon.json","ca3d163bab055381827226140568f3bef7eaac187cebd76878e0b63e9e442356",3,0o400)
  mark("engine_binaries_begin")
  for k,v in m["engine"]["files"].items():copy(MEDIA/k,ROOT/"bin"/k,v["sha256"],v["size"],0o500)
  copy(MEDIA/"stage4-disposable-slots.oci.tar",ROOT/"stage4-disposable-slots.oci.tar",n.OCI,2058240,0o400)
  put(STATE/"first-intent.json",{"boot":boot,"challenge":challenge,"disk":disk,"manifest":manifest})
 else:
  same_dir(ROOT,0o700);same_dir(STATE,0o700)
  first=jsonfile(marker,0o400,4096);intent=jsonfile(STATE/"first-intent.json",0o400,1024)
  need(first["intent"]==intent and intent["boot"]!=boot and intent["challenge"]!=challenge and intent["disk"]==disk and intent["manifest"]==manifest)
 mark("engine_copy_done")
 mark("engine_hash_begin")
 same_dir(STATE/"role-proof",0o700)
 lock=n.guard(STATE/"role-proof/producer.lock",stat.S_ISREG)
 need(lock.st_size==0 and lock.st_nlink==1 and stat.S_IMODE(lock.st_mode)==0o400)
 for asset,size,sha in ASSETS:n.leaf(ROOT/asset,size,sha,0o400)
 for k,v in m["engine"]["files"].items():n.leaf(ROOT/"bin"/k,v["size"],v["sha256"],0o500)
 n.leaf(ROOT/"stage4-disposable-slots.oci.tar",2058240,n.OCI,0o400)
 need(hashlib.sha256(read(ROOT/"daemon.json",0o400,16)).hexdigest()=="ca3d163bab055381827226140568f3bef7eaac187cebd76878e0b63e9e442356")
 need(hashlib.sha256(read(Path("/etc/systemd/system")/UNIT,0o644,8192)).hexdigest()=="fc512c5706fc04ee5829f5f3841f788eb51046a43c314d552f991f065fdef3a8")
 mark("engine_hash_done")
 empty_dir(RUN);empty_dir(RUN/"empty-config")
 put(RUN/"engine-input.json",{"scope":"stage4-disposable-only","boot":boot,"challenge":challenge,"engineManifest":manifest})
 strict_aa_before_engine(n,mark)
 mark("engine_dbus_begin")
 effective_start(mark)
 mark("engine_active")
 need(aa_profile_enforced())
 mark("engine_aa_enforced")
 # Type=notify, no restart; still require endpoint binding before docker.
 witness=n.endpoint()
 mark("engine_endpoint_ok")
 volume=STATE/"engine"/"volumes"/VOL/"_data"
 if ordinal==1:
  load,makevol,a,b=plan(1)
  mark("engine_oci_begin")
  call(load,30)
  mark("engine_oci_done")
  call(makevol)
  v=n.docker("volume","inspect","--format","{{json .}}",VOL)
  need(v["Driver"]=="local" and v["Mountpoint"]==str(volume) and not v["Options"])
  s=n.guard(volume,stat.S_ISDIR);need(not list(volume.iterdir()))
  fd=os.open(volume,os.O_NOFOLLOW|os.O_DIRECTORY|os.O_RDONLY|os.O_CLOEXEC)
  try:
   need(n.identity(os.fstat(fd))==n.identity(s));os.fchown(fd,1001,1001);os.fchmod(fd,0o700);os.fsync(fd)
  finally:os.close(fd)
  mark("engine_volume_ok")
  call(a);call(b)
  mark("engine_created")
  n.main(manifest,challenge)
  mark("engine_preflight_ok")
 v=n.docker("volume","inspect","--format","{{json .}}",VOL)
 need(v["Driver"]=="local" and v["Mountpoint"]==str(volume) and not v["Options"])
 s=n.guard(volume,stat.S_ISDIR,1001);need(stat.S_IMODE(s.st_mode)==0o700)
 images={};containers={}
 for role in n.SLOT:
  im=n.docker("image","inspect","--format","{{json .}}","stage4-disposable-"+role+":fixture-v1");n.image(im,role)
  co=n.docker("container","inspect","--format","{{json .}}","stage4-disposable-"+role+"-fixture-v1")
  if ordinal==2:
   st=co["State"];need(st["Status"] in ("created","exited") and st["Running"] is False and type(st["Pid"])is int and st["Pid"]==0)
   co={**co,"State":{**st,"Status":"created"}} # reuse exact immutable setup validator
  need(n.container(co,role)==im["Id"] and pin(co["Id"]))
  images[role]=im["Id"];containers[role]=co["Id"]
 now={"images":images,"containers":containers,"volume":[s.st_dev,s.st_ino]}
 need(n.endpoint()==witness)
 if ordinal==1:put(marker,{"intent":{"boot":boot,"challenge":challenge,"disk":disk,"manifest":manifest},"identity":now})
 else:need(first["identity"]==now)
 mark("engine_recorded")
if __name__=="__main__":
 try:
  need(len(sys.argv)==6 and sys.argv[1]=="--one-fixture-boot" and sys.argv[2] in ("1","2"))
  main(int(sys.argv[2]),*sys.argv[3:])
 except (ValueError,OSError,KeyError,TypeError,IndexError,RecursionError,subprocess.SubprocessError):
  if len(sys.argv)==6:trace(sys.argv[4],"engine_bootstrap_hold")
  print("STAGE4_DISPOSABLE_GUEST_BOOTSTRAP_HOLD")
  raise SystemExit(75) from None
 print("STAGE4_DISPOSABLE_GUEST_BOOTSTRAP_READY")
