"""Private NIC-less fixture power condition; never calls poweroff or mutates a unit."""
import contextlib, json, os, re, selectors, stat, subprocess, sys, time, uuid

STATE="/var/lib/stage4-disposable-cold-v2/role-proof"
CLOUD="/var/lib/cloud/data"
RUN="/run/stage4-disposable-cold-v2"
ENTRY="/opt/stage4-disposable-cold-v2/power_gate_wal_v1.py"
FIELDS=set("Id LoadState RemainAfterExit ActiveState SubState Result ExecMainCode ExecMainStatus".split())
OK={"Id":"cloud-final.service","LoadState":"loaded","RemainAfterExit":"yes","ActiveState":"active",
    "SubState":"exited","Result":"success","ExecMainCode":"1","ExecMainStatus":"0"}
WAIT={"Id":"cloud-final.service","LoadState":"loaded","RemainAfterExit":"yes","ActiveState":"activating",
      "SubState":"start","Result":"success","ExecMainCode":"0","ExecMainStatus":"0"}
def need(x):
    if not x: raise ValueError("fixture power condition")
def pin(x):return type(x)is str and bool(re.fullmatch(r"[a-f0-9]{64}",x)) and x!="0"*64
def pairs(rows):
    a={}
    for k,v in rows:
        need(k not in a);a[k]=v
    return a
def canonical(obj):return (json.dumps(obj,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()
def decode(raw):
    q=json.loads(raw,object_pairs_hook=pairs);need(type(q)is dict and canonical(q)==raw);return q
def ident(s):return (s.st_dev,s.st_ino,s.st_size,s.st_ctime_ns,s.st_mtime_ns,s.st_nlink,s.st_uid,s.st_gid,s.st_mode)
@contextlib.contextmanager
def directory(path):
    need(path in (STATE,CLOUD,RUN))
    fd=os.open("/",os.O_DIRECTORY|os.O_NOFOLLOW|os.O_RDONLY|os.O_CLOEXEC)
    try:
        for part in path.split("/")[1:]:
            n=os.open(part,os.O_DIRECTORY|os.O_NOFOLLOW|os.O_RDONLY|os.O_CLOEXEC,dir_fd=fd)
            os.close(fd);fd=n
            s=os.fstat(fd);need(s.st_uid==s.st_gid==0 and not stat.S_IMODE(s.st_mode)&0o022)
        if path in (STATE,RUN):need(stat.S_IMODE(os.fstat(fd).st_mode)==0o700)
        yield fd
    finally:os.close(fd)
@contextlib.contextmanager
def held(path,name,cap,modes):
    with directory(path) as d, os.fdopen(os.open(name,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC|os.O_NONBLOCK,dir_fd=d),"rb") as h:
        s=os.fstat(h.fileno());need(stat.S_ISREG(s.st_mode) and s.st_uid==s.st_gid==0 and s.st_nlink==1 and stat.S_IMODE(s.st_mode) in modes and 0<s.st_size<=cap)
        raw=h.read(cap+1);need(len(raw)==s.st_size)
        def stable():
            now=os.fstat(d); p=os.stat(path,follow_symlinks=False)
            need((now.st_dev,now.st_ino)==(p.st_dev,p.st_ino) and ident(os.fstat(h.fileno()))==ident(s)==ident(os.stat(name,dir_fd=d,follow_symlinks=False)))
        stable();yield raw,stable;stable()
def boot():
    with open("/proc/sys/kernel/random/boot_id","rb") as f:raw=f.read(40)
    v=raw.decode("ascii").removesuffix("\n");u=uuid.UUID(v)
    need(raw==(v+"\n").encode() and str(u)==v and u.version==4);return v
def show(deadline):
    opts=["/usr/bin/systemctl","--system","--no-pager","--no-ask-password","show","cloud-final.service",*(f"--property={k}" for k in sorted(FIELDS))]
    with subprocess.Popen(opts,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,env={"PATH":"/usr/bin:/bin","LANG":"C","LC_ALL":"C","SYSTEMD_PAGER":"cat"}) as p:
        try:
            raw=bytearray()
            with selectors.DefaultSelector() as sel:
                sel.register(p.stdout,selectors.EVENT_READ)
                while True:
                    left=deadline-time.monotonic();need(left>0 and sel.select(left))
                    b=os.read(p.stdout.fileno(),1025-len(raw))
                    if not b:break
                    raw.extend(b);need(len(raw)<=1024)
            need(p.wait(timeout=max(.001,deadline-time.monotonic()))==0)
            rows=raw.decode("ascii").splitlines()
            for l in rows:need(l.count("=")==1)
            q=pairs(l.split("=",1) for l in rows);need(set(q)==FIELDS)
            return q
        finally:
            if p.poll() is None:p.kill();p.wait(timeout=1)
def settle(deadline,read=show,clock=time.monotonic,sleep=time.sleep):
    while clock()<deadline:
        q=read(deadline)
        if q==OK:
            need(clock()<deadline);return
        need(q==WAIT)
        sleep(min(.05,max(0,deadline-clock())))
    need(False)
def verify(raw,marker,instance,ordinal,manifest,challenge,disk,b):
    need(instance==(f"iid-stage4-fixture-{ordinal}-"+challenge[:24]+"\n").encode())
    q=decode(raw)
    need(q.get("scope")=="synthetic-docker-wal-only" and q.get("version")=="stage4-disposable-docker-wal/v1"
         and type(q.get("ordinal")) is int and q["ordinal"]==ordinal and q.get("manifest")==manifest
         and q.get("launchChallenge")==challenge and q.get("disk")==disk and q.get("boot")==b)
    m=json.loads(marker,object_pairs_hook=pairs)
    need(m=={"scope":"stage4-disposable-only","boot":b,"challenge":challenge,"engineManifest":manifest})
def main(argv):
    need(os.geteuid()==0 and len(argv)==5 and argv[0]=="--permit" and argv[1] in ("1","2"))
    ordinal=int(argv[1]);manifest,challenge,disk=argv[2:];need(all(map(pin,(manifest,challenge,disk))))
    b=boot()
    with held(STATE,f"boot{ordinal}.json",2048,(0o400,)) as (raw,rr), held(RUN,"engine-input.json",512,(0o400,)) as (marker,mr), held(CLOUD,"instance-id",96,(0o600,0o644)) as (iid,ir):
        verify(raw,marker,iid,ordinal,manifest,challenge,disk,b)
        settle(time.monotonic()+2)
        need(boot()==b);rr();mr();ir()
    return 0
if __name__=="__main__":
    try:need(__file__==ENTRY); code=main(sys.argv[1:])
    except Exception:
        print("STAGE4_DISPOSABLE_WAL_POWER_HOLD",flush=True);code=1
    raise SystemExit(code)
