"""Private NIC-less Noble fixture only; no Engine writes or service actions.

Requires trusted outer -nic none proof, a fresh NoCloud instance, root-owned
marker/provisioning, sealed and installed Engine, loaded local OCI archive and
two created (never run) containers sharing the empty prepared NoCopy volume.
Host must pass the independently pinned exact engine manifest hash.
READY here is NOT workload readiness or the shutdown condition.
"""
import hashlib,json,os,re,selectors,stat,subprocess,sys,time,uuid,socket,struct
from pathlib import Path
ROOT=Path("/opt/stage4-disposable-cold-v2")
RUN=Path("/run/stage4-disposable-cold-v2")
DATA=Path("/var/lib/stage4-disposable-cold-v2/engine")
OCI="c83e5e8182dcc8564fa383900f4fc9c845d5d8f0c5823e8884276d785cbc1741"
VENDOR="6813af07af22b513006ef8c5a06ce9de8e19342274fdd300999ebd11ef5501d9"
LAYER="sha256:a469f82c025c58f8ceaa8924719252b475bab77f1fd1c45ffb23796cac1dd85c"
SLOT={
 "old":("cf31acdd0c6ab8889f16ce9740f112b15ce5d51b83d21da95b2aeeb4ec1e594d","c47ea3dada7b161d2cfbdc90842263c9d94aecf8694cbbb87ba192348c57e1ed"),
 "new":("baac73332aef73e7d29806759b63dca83c1dc6aead5b7175045b4613b21e4c77","b58ae8dfbf3ee2ebd66151c39eca39824e343cfc8a945f38f3074f504626a57d")}
BIN=set("docker dockerd containerd containerd-shim-runc-v2 runc ctr docker-init docker-proxy".split())
VOLUME="stage4-disposable-data-fixture-v1"
SOCK=RUN/"docker.sock"
UNIT="stage4-disposable-engine-v1.service"

def need(b):
 if not b: raise ValueError("fixture identity or shape")
def pin(s):
 return type(s) is str and bool(re.fullmatch(r"[a-f0-9]{64}",s)) and s!="0"*64
def guard(path, kind, uid=0):
 need(path.is_absolute() and ".." not in path.parts)
 for parent in reversed(path.parents):
  s=parent.lstat();need(stat.S_ISDIR(s.st_mode) and s.st_uid==0 and not s.st_mode&0o022)
 s=path.lstat();need(kind(s.st_mode) and s.st_uid==uid and s.st_gid==uid and not s.st_mode&0o022)
 return s
def identity(s):
 return (s.st_dev,s.st_ino,s.st_mode,s.st_nlink,s.st_uid,s.st_gid,s.st_size,s.st_ctime_ns,s.st_mtime_ns)
def leaf(path,length,expected,mode):
 before=guard(path,stat.S_ISREG);need(before.st_nlink==1 and before.st_size==length and stat.S_IMODE(before.st_mode)==mode)
 with os.fdopen(os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC),"rb") as f:
  s=os.fstat(f.fileno());need(identity(s)==identity(before))
  h=hashlib.sha256();n=0
  while True:
   b=f.read(1048576)
   if not b:break
   n+=len(b);need(n<=length);h.update(b)
  need(n==length and h.hexdigest()==expected and identity(os.fstat(f.fileno()))==identity(before)==identity(path.lstat()))
def pairs(rows):
 d={}
 for k,v in rows:
  need(k not in d); d[k]=v
 return d
def read_json(path,cap,expected=None):
 s=guard(path,stat.S_ISREG);need(s.st_nlink==1 and s.st_mode&0o777==0o400 and 0<s.st_size<=cap)
 with os.fdopen(os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC),"rb") as f:
  need(identity(os.fstat(f.fileno()))==identity(s)==identity(path.lstat()));b=f.read(cap+1);need(len(b)==s.st_size and identity(os.fstat(f.fileno()))==identity(s)==identity(path.lstat()))
 if expected is not None:need(hashlib.sha256(b).hexdigest()==expected)
 data=json.loads(b,object_pairs_hook=pairs);need(type(data)is dict)
 return data
def command(argv,limit=16384):
 env={"PATH":str(ROOT/"bin")+":/usr/bin:/bin","LANG":"C","HOME":str(RUN),"DOCKER_CONFIG":str(RUN/"empty-config")}
 end=time.monotonic()+3
 with subprocess.Popen(argv,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,env=env) as p:
  try:
   with selectors.DefaultSelector() as sel:
    sel.register(p.stdout,selectors.EVENT_READ);b=bytearray()
    while True:
     left=end-time.monotonic();need(left>0 and sel.select(left))
     z=os.read(p.stdout.fileno(),min(4096,limit+1-len(b)))
     if not z:break
     b.extend(z);need(len(b)<=limit)
   need(p.wait(timeout=max(0.01,end-time.monotonic()))==0)
   return bytes(b).decode("utf-8").strip()
  finally:
   if p.poll() is None:p.kill();p.wait(timeout=1)
def docker(*args):
 return json.loads(command([str(ROOT/"bin/docker"),"--host","unix://"+str(SOCK),*args]),object_pairs_hook=pairs)
def labels(role):
 return {"org.tarkovstats.lab-scope":"stage4-disposable-only","org.tarkovstats.lab-slot":role}
def config(row,role):
 need(row["User"]=="1001:1001" and row["Entrypoint"]==["/workload"] and row["Cmd"]==[role,"/data"] and row["StopSignal"]=="SIGTERM" and row["Labels"]==labels(role))
def image(row,role):
 c,m=SLOT[role]
 need(row["Id"] in ("sha256:"+c,"sha256:"+m) and row["Os"]=="linux" and row["Architecture"]=="amd64" and row["RootFS"]=={"Type":"layers","Layers":[LAYER]})
 config(row["Config"],role)
def container(row,role):
 config(row["Config"],role)
 need(row["State"]["Status"]=="created" and type(row["State"]["Pid"])is int and row["State"]["Pid"]==0 and row["State"]["Running"] is False)
 h=row["HostConfig"]
 need(h["NetworkMode"]=="none" and h["Privileged"] is False and h["PublishAllPorts"] is False and not h.get("PortBindings") and not h.get("Binds") and h["RestartPolicy"]=={"Name":"no","MaximumRetryCount":0})
 m,=h["Mounts"]
 need(m["Type"]=="volume" and m["Source"]==VOLUME and m["Target"]=="/data" and m["VolumeOptions"]["NoCopy"] is True)
 actual,=row["Mounts"]
 need(actual["Type"]=="volume" and actual["Name"]==VOLUME and actual["Destination"]=="/data" and actual["RW"] is True and actual["Source"]==str(DATA/"volumes"/VOLUME/"_data"))
 return row["Image"]
def endpoint_shape(s, pid, peer):
 need(stat.S_ISSOCK(s.st_mode) and stat.S_IMODE(s.st_mode)==0o660 and s.st_uid==s.st_gid==0 and s.st_nlink==1)
 need(type(pid) is int and pid>1 and peer==(pid,0,0))
def endpoint():
 private=guard(RUN,stat.S_ISDIR)
 need(stat.S_IMODE(private.st_mode)==0o700)
 p=command(["/usr/bin/systemctl","show",UNIT,"--property=MainPID","--value"])
 need(bool(re.fullmatch(r"[1-9][0-9]{0,9}",p)))
 pid=int(p);need(pid>1 and os.path.samefile(f"/proc/{pid}/exe",ROOT/"bin/dockerd"))
 def generation():
  data=Path(f"/proc/{pid}/stat").read_text().rsplit(")",1)[1].split()
  need(data[19].isascii() and data[19].isdigit())
  return int(data[19])
 first=SOCK.lstat();start=generation()
 endpoint_shape(first,pid,(pid,0,0))
 with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as s:
  s.settimeout(2)
  s.connect(str(SOCK))
  peer=struct.unpack("3i",s.getsockopt(socket.SOL_SOCKET,socket.SO_PEERCRED,struct.calcsize("3i")))
 endpoint_shape(first,pid,peer)
 need(identity(SOCK.lstat())==identity(first) and identity(RUN.lstat())==identity(private) and generation()==start)
 return pid,start,identity(first),identity(private)
def main(manifest,challenge):
 need(os.geteuid()==0 and pin(manifest) and pin(challenge))
 need(Path("/proc/1/comm").read_text().strip()=="systemd")
 osrelease=dict(l.split("=",1) for l in Path("/usr/lib/os-release").read_text().splitlines() if "=" in l)
 need(osrelease.get("ID","").strip('"')=="ubuntu" and osrelease.get("VERSION_CODENAME","").strip('"')=="noble")
 need([x.partition(":")[0].strip() for x in Path("/proc/net/dev").read_text().splitlines()[2:]]==["lo"])
 need(len(Path("/proc/net/route").read_text().splitlines())==1)
 marker=read_json(RUN/"engine-input.json",512)
 boot=Path("/proc/sys/kernel/random/boot_id").read_text().strip()
 need(str(uuid.UUID(boot))==boot and uuid.UUID(boot).version==4)
 need(marker=={"scope":"stage4-disposable-only","boot":boot,"challenge":challenge,"engineManifest":manifest})
 need(Path("/var/lib/cloud/data/instance-id").read_text().strip()=="iid-stage4-fixture-1-"+challenge[:24])
 q=read_json(ROOT/"manifest.json",16384,manifest)
 need(q["engine"]["source"]["sha256"]==VENDOR and set(q["engine"]["files"])==BIN)
 for n,r in q["engine"]["files"].items():leaf(ROOT/"bin"/n,r["size"],r["sha256"],0o500)
 leaf(ROOT/"stage4-disposable-slots.oci.tar",2058240,OCI,0o400)
 witness=endpoint()
 controllers=set(Path("/sys/fs/cgroup/cgroup.controllers").read_text().split())
 need({"cpu","memory","pids"}<=controllers)
 info=docker("info","--format",'{"version":{{json .ServerVersion}},"cgroup":{{json .CgroupDriver}},"cgroupv":{{json .CgroupVersion}},"root":{{json .DockerRootDir}}}')
 need(info=={"version":"29.10.2","cgroup":"systemd","cgroupv":"2","root":str(DATA)})
 v=docker("volume","inspect","--format","{{json .}}",VOLUME)
 volume=DATA/"volumes"/VOLUME/"_data";need(v["Driver"]=="local" and v["Mountpoint"]==str(volume) and not v["Options"])
 s=guard(volume,stat.S_ISDIR,1001);need(stat.S_IMODE(s.st_mode)==0o700 and not list(volume.iterdir()))
 for role in SLOT:
  tag="stage4-disposable-"+role+":fixture-v1"
  im=docker("image","inspect","--format","{{json .}}",tag);image(im,role)
  co=docker("container","inspect","--format","{{json .}}","stage4-disposable-"+role+"-fixture-v1")
  need(container(co,role)==im["Id"])
 need(identity(guard(volume,stat.S_ISDIR,1001))==identity(s) and not list(volume.iterdir()))
 need(endpoint()==witness)
 print("STAGE4_DISPOSABLE_ENGINE_PREFLIGHT_READY",flush=True)
if __name__=="__main__":
 try:
  need(len(sys.argv)==4 and sys.argv[1]=="--one-fixture-readback")
  main(*sys.argv[2:])
 except (ValueError,TypeError,OSError,KeyError,subprocess.SubprocessError,RecursionError):
  print("STAGE4_DISPOSABLE_ENGINE_PREFLIGHT_HOLD")
  raise SystemExit(75) from None
