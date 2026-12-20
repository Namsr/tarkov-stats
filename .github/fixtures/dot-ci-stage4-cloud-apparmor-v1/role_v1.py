"""NIC-less fixture guest only. Not a deployment or production controller."""
import base64,contextlib,fcntl,hashlib,io,json,os,re,sqlite3,stat,sys,time,uuid
from pathlib import Path

TRACE=["role_enter","role_inputs_ok","role_engine_ok","role_claim","role_containers_bound","role_intent_synced","role_old_start_before","role_old_start_after","role_old_start_elapsed3","role_old_wal_ready","role_old_stop_before","role_old_stop_after","role_terminal_ledger","role_receipt_written","role_parse_refused","role_refused","role_role_shape_error","role_slot_sqlite_error","role_os_error"]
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

# The isolated guest's sole dependency is one sealed absolute sibling.
def load_preflight():
    import types
    root=Path("/opt/stage4-disposable-cold-v2")
    path=root/"preflight_v2.py"
    if Path(__file__)!=root/"role_v1.py":raise ValueError("unapproved fixture path")
    for d in (Path("/"),Path("/opt"),root):
        st=d.lstat()
        if not stat.S_ISDIR(st.st_mode) or st.st_uid!=0 or st.st_mode&0o022:
            raise ValueError("unsealed dependency path")
    with os.fdopen(os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC),"rb") as f:
        st=os.fstat(f.fileno());raw=f.read(9213)
        if not(stat.S_ISREG(st.st_mode) and st.st_uid==st.st_gid==0 and st.st_nlink==1 and stat.S_IMODE(st.st_mode)==0o400 and st.st_size==len(raw)==9212):
            raise ValueError("unsealed dependency shape")
        def ident(s):return (s.st_dev,s.st_ino,s.st_mode,s.st_uid,s.st_gid,s.st_nlink,s.st_size,s.st_ctime_ns,s.st_mtime_ns)
        if ident(st)!=ident(os.fstat(f.fileno())) or ident(st)!=ident(path.lstat()) or hashlib.sha256(raw).hexdigest()!="8defabb6eadbc6f5181434a7e92af8b31f4171f4476d1b0dbdc9fe1d1dbeff70":
            raise ValueError("unsealed dependency content")
    m=types.ModuleType("stage4_pinned_preflight")
    exec(compile(raw,str(path),"exec"),m.__dict__)
    return m
try:
    if __name__=="__main__":p=load_preflight()
    else:import preflight_v2 as p  # private model tests only
except (ValueError,OSError) as exc:
    if len(sys.argv)==7:trace(sys.argv[4],"role_parse_refused")
    print("STAGE4_DURABLE_ROLE_PRODUCER_HOLD",flush=True);raise SystemExit(75) from None

WORKLOAD="82a858d8fe90119f8b8aebfb665c1e4fc5041b80074d01eaebbfbb1dc5fd668a"
ROOT=p.ROOT; STATE=p.DATA.parent/"role-proof"; VOL=p.DATA/"volumes"/p.VOLUME/"_data"
CONTAINER={r:"stage4-disposable-"+r+"-fixture-v1" for r in p.SLOT}
OLD=[("old","ready")]; NEW=OLD+[("old","term"),("new","ready")]
CLOSED=NEW+[("new","term")]; RETURNED=CLOSED+[("old","ready")]
def dig(obj): return hashlib.sha256(json.dumps(obj,sort_keys=True,separators=(",",":")).encode()).hexdigest()
def need(x): p.need(x)
def commit(path,obj):
    need(not os.path.lexists(path))
    data=(json.dumps(obj,sort_keys=True,separators=(",",":"))+"\n").encode()
    fd=os.open(path.parent,os.O_DIRECTORY|os.O_NOFOLLOW)
    try:
        # Distinct temporary inode, atomic no-clobber publication, parent fsync.
        with open(path.with_suffix(".pending"),"xb",opener=lambda x,f:os.open(x,f|os.O_NOFOLLOW,0o400)) as stream:
            stream.write(data);stream.flush();os.fsync(stream.fileno())
        os.link(path.with_suffix(".pending").name,path.name,src_dir_fd=fd,dst_dir_fd=fd,follow_symlinks=False)
        os.unlink(path.with_suffix(".pending").name,dir_fd=fd);os.fsync(fd)
    finally: os.close(fd)
    return data
def write_receipt(path,out,challenge):
    raw=commit(path,out)
    need(len(raw)<=2048)
    print("STAGE4_ROLE_RECEIPT:"+challenge+":"+base64.b64encode(raw).decode("ascii"),flush=True)
def read(path): return p.read_json(path,8192)
def cmd(*a):
    return p.command([str(ROOT/"bin/docker"),"--host","unix://"+str(p.SOCK),*a])
def inode(s): return s.st_dev,s.st_ino
def slot_lock(path,active):
    s=p.guard(path,stat.S_ISREG,1001);need(s.st_nlink==1 and stat.S_IMODE(s.st_mode)==0o600)
    with os.fdopen(os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC),"rb") as f:
        need(inode(os.fstat(f.fileno()))==inode(s)==inode(path.lstat()))
        held=False
        try:fcntl.flock(f,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError:held=True
        need(held is active and inode(os.fstat(f.fileno()))==inode(path.lstat()))
    return inode(s)

def ledger():
    db=VOL/"fixture.db"
    s=p.guard(db,stat.S_ISREG,1001);need(s.st_nlink==1)
    for suf in ("-wal","-shm"):
        q=Path(str(db)+suf)
        if os.path.lexists(q):need(p.guard(q,stat.S_ISREG,1001).st_nlink==1)
    with contextlib.closing(sqlite3.connect(db.as_uri()+"?mode=ro",uri=True,timeout=.25)) as con:
        con.execute("PRAGMA query_only=ON")
        rows=con.execute("SELECT slot,event FROM ledger ORDER BY rowid LIMIT 8").fetchall()
    need(inode(p.guard(db,stat.S_ISREG,1001))==inode(s));return rows,inode(s)
def verify_phase2(seed,manifest,challenge,disk,boot,daemon,vol,roles,ids,rows,db,pids):
    need(seed["kind"]=="stage4-seed-v1" and seed["selection"]=="candidate-next-fixture-boot-only")
    need(seed["manifest"]==manifest and seed["disk"]==disk and seed["roles"]==roles and seed["ids"]==ids)
    need(seed["boot"]!=boot and seed["challenge"]!=challenge and seed["daemon"]!=daemon)
    need(seed["vol"]==list(vol) and seed["db"]==list(db) and rows==OLD+[("old","term")] and not any(pids))

def run(ord,manifest,challenge,disk,auth):
    need(os.geteuid()==0 and ord in (1,2) and all(map(p.pin,(manifest,challenge,disk,auth))))
    trace(challenge,"role_enter")
    need(Path("/proc/1/comm").read_text().strip()=="systemd")
    osrelease=dict(l.split("=",1) for l in Path("/usr/lib/os-release").read_text().splitlines() if "=" in l)
    need(osrelease.get("ID","").strip(chr(34))=="ubuntu" and osrelease.get("VERSION_CODENAME","").strip(chr(34))=="noble")
    need([x.partition(":")[0].strip() for x in Path("/proc/net/dev").read_text().splitlines()[2:]]==["lo"])
    need(len(Path("/proc/net/route").read_text().splitlines())==1)
    boot=Path("/proc/sys/kernel/random/boot_id").read_text().strip();need(str(uuid.UUID(boot))==boot and uuid.UUID(boot).version==4)
    marker=read(p.RUN/"engine-input.json")
    need(marker=={"scope":"stage4-disposable-only","boot":boot,"challenge":challenge,"engineManifest":manifest})
    need(Path("/var/lib/cloud/data/instance-id").read_text().strip()==f"iid-stage4-fixture-{ord}-"+challenge[:24])
    q=p.read_json(ROOT/"manifest.json",16384,manifest)
    need(q["engine"]["source"]["sha256"]==p.VENDOR and set(q["engine"]["files"])==p.BIN)
    for n,r in q["engine"]["files"].items():p.leaf(ROOT/"bin"/n,r["size"],r["sha256"],0o500)
    p.leaf(ROOT/"stage4-disposable-slots.oci.tar",2058240,p.OCI,0o400)
    trace(challenge,"role_inputs_ok")
    eng=p.endpoint();daemon=dig([boot,eng]);vol=inode(p.guard(VOL,stat.S_ISDIR,1001))
    info=p.docker("info","--format",'{"version":{{json .ServerVersion}},"cgroup":{{json .CgroupDriver}},"cgroupv":{{json .CgroupVersion}},"root":{{json .DockerRootDir}}}')
    need(info=={"version":"29.10.2","cgroup":"systemd","cgroupv":"2","root":str(p.DATA)})
    trace(challenge,"role_engine_ok")
    state_dir=p.guard(STATE,stat.S_ISDIR);need(stat.S_IMODE(state_dir.st_mode)==0o700)
    # Caller must precreate this fixture-only lock as a root-owned 0400 file.
    lock=STATE/"producer.lock";need(stat.S_IMODE(p.guard(lock,stat.S_ISREG).st_mode)==0o400)
    with open(lock,"rb",opener=lambda path,flags:os.open(path,flags|os.O_NOFOLLOW)) as guard:
        fcntl.flock(guard,fcntl.LOCK_EX|fcntl.LOCK_NB)
        trace(challenge,"role_claim")
        proof(ord,manifest,challenge,disk,auth,boot,eng,daemon,vol)

def proof(ord,manifest,challenge,disk,auth,boot,eng,daemon,vol):
    ids={}; roles={}; steps=[]; observed_db=None; observed_lock=None
    for role,name in CONTAINER.items():
        co=p.docker("container","inspect","--format","{{json .}}",name)
        cid=co["Id"];need(p.pin(cid) and co["Name"]=="/"+name)
        im=p.docker("image","inspect","--format","{{json .}}",co["Image"]);p.image(im,role);need(co["Image"]==im["Id"])
        ids[role]=cid
    need(len(set(ids.values()))==2)
    def status(role):
        co=p.docker("container","inspect","--format","{{json .}}",ids[role]);need(co["Id"]==ids[role])
        need(co["Name"]=="/"+CONTAINER[role] and co["Image"] in tuple("sha256:"+x for x in p.SLOT[role]))
        s=co["State"];pid=s["Pid"];need(type(pid) is int and s["Status"] in ("running","created","exited"))
        if s["Status"]=="running":
            need(pid>1 and co.get("AppArmorProfile")=="docker-default")
            with open(f"/proc/{pid}/attr/apparmor/current","rb") as profile:
                need(profile.read(256).strip()==b"docker-default (enforce)")
            need(Path(f"/proc/{pid}/exe").readlink().name=="workload")
            with open(f"/proc/{pid}/exe","rb") as f:
                payload=f.read(2035705);need(len(payload)==2035704 and hashlib.sha256(payload).hexdigest()==WORKLOAD)
            need(s["Running"] is True and not any(s.get(k) for k in ("Paused","Restarting","OOMKilled","Dead")))
        else:
            need(pid==0 and s["Running"] is False)
            if s["Status"]=="exited":need(s["ExitCode"]==0 and not s["OOMKilled"] and not s["Error"])
        stable=dict(co);stable["State"]={"Status":"created","Pid":0,"Running":False};p.container(stable,role)
        need(not co["NetworkSettings"].get("Ports"))
        return s["Status"],pid,s["StartedAt"],s["FinishedAt"]
    def pair():
        need(p.endpoint()==eng and inode(p.guard(VOL,stat.S_ISDIR,1001))==vol)
        a,b=(status(x) for x in ("old","new"));need(not(a[1] and b[1]));return a,b
    initial=pair()
    trace(challenge,"role_containers_bound")
    roles={"stock":dig([ids["old"],p.SLOT["old"]]),"candidate":dig([ids["new"],p.SLOT["new"]])}
    def snapshot(rows,selected):
        nonlocal observed_db,observed_lock
        before=pair(); fl=slot_lock(VOL/"fixture.lock",selected is not None); obs,db=ledger()
        need(obs==rows and before==pair())
        expect={"old":(True,False),"new":(False,True),None:(False,False)}[selected]
        need(tuple(bool(x[1]) for x in before)==expect)
        if observed_db is None:observed_db=db
        if observed_lock is None:observed_lock=fl
        need(observed_db==db and observed_lock==fl)
        return before
    def mark(event,role,wal,old,new):
        slot={"old":"stock","new":"candidate",None:"none"}[role]
        steps.append(dict(seq=len(steps)+1,event=event,walReadback=wal,exclusiveWriter=slot,oldEffects=old,candidateEffects=new))
    def await_ready(expected,role):
        end=time.monotonic()+8
        while time.monotonic()<end:
            try:return snapshot(expected,role)
            except (OSError,ValueError,sqlite3.Error):time.sleep(.15)
        raise ValueError("readiness")
    def start(role):
        need(not any(x[1] for x in pair()))
        cid=ids[role]
        if role=="old":trace(challenge,"role_old_start_before")
        started=time.monotonic()
        try:
            need(cmd("container","start",cid)==cid)
        except (OSError,ValueError):
            if role=="old" and time.monotonic()-started>=3:trace(challenge,"role_old_start_elapsed3")
            raise
        if role=="old":trace(challenge,"role_old_start_after")
    def stop(role):
        a,b=pair();need((a if role=="old" else b)[1]>0)
        if role=="old":trace(challenge,"role_old_stop_before")
        cid=ids[role];need(cmd("container","stop","--timeout","2",cid)==cid)
        a,b=pair();need((a if role=="old" else b)[0]=="exited")
        if role=="old":trace(challenge,"role_old_stop_after")
    def receipt(generation):
        return dict(version="stage4-disposable-docker-wal/v1",manifest=manifest,boot=boot,ordinal=ord,disk=disk,
              dbDev=observed_db[0],dbIno=observed_db[1],scope="synthetic-docker-wal-only",roles=roles,steps=steps,
              launchChallenge=challenge,daemonGeneration=daemon,writerGeneration=dig(generation),volDev=vol[0],volIno=vol[1])
    if ord==1:
        need(all(s[0]=="created" for s in initial) and not list(VOL.iterdir()))
        commit(STATE/"boot1.intent.json",{"boot":boot,"challenge":challenge})
        trace(challenge,"role_intent_synced");start("old")
        a=await_ready(OLD,"old");trace(challenge,"role_old_wal_ready");mark("stock_selected","old",False,1,0);mark("stock_wal_ready","old",True,1,0)
        stop("old");snapshot(OLD+[("old","term")],None);trace(challenge,"role_terminal_ledger")
        seed=dict(kind="stage4-seed-v1",selection="candidate-next-fixture-boot-only",manifest=manifest,
                  challenge=challenge,disk=disk,boot=boot,daemon=daemon,vol=vol,db=observed_db,roles=roles,ids=ids)
        commit(STATE/"selection.json",seed);out=receipt([boot,ids["old"],a[0]])
    else:
        seed=read(STATE/"selection.json");row,db=ledger()
        verify_phase2(seed,manifest,challenge,disk,boot,daemon,vol,roles,ids,row,db,[x[1] for x in initial])
        need(initial[0][0]=="exited" and initial[1][0]=="created")
        observed_db=db
        # Exact authorization is externally selected and bound to this run (not minted here).
        need(auth==dig(["stage4-explicit-fixture-return-v1",manifest,disk,challenge]))
        commit(STATE/"boot2.intent.json",{"boot":boot,"challenge":challenge});start("new")
        a=await_ready(NEW,"new");mark("candidate_selected","new",False,0,1);mark("candidate_wal_ready","new",True,0,1)
        # Exercise the durable no-replay entry point itself; do not invoke Docker.
        try: commit(STATE/"boot2.intent.json",{"invalid":"retry"})
        except (FileExistsError,ValueError): pass
        else: raise ValueError("replay did not hold")
        snapshot(NEW,"new");mark("uncertainty_held","new",False,0,1)
        stop("new");snapshot(CLOSED,None);mark("candidate_terminal",None,False,0,1)
        commit(STATE/"return.intent.json",{"boot":boot,"returnAuthorization":auth})
        mark("explicit_return_authorized",None,False,0,1)
        start("old");a=await_ready(RETURNED,"old")
        mark("stock_returned","old",False,1,1);mark("stock_wal_ready","old",True,1,1)
        out=receipt([boot,ids["old"],a[0]])
        stop("old");snapshot(RETURNED+[("old","term")],None)
    write_receipt(STATE/f"boot{ord}.json",out,challenge)
    trace(challenge,"role_receipt_written")

if __name__=="__main__":
    try:
        need(len(sys.argv)==7 and sys.argv[1]=="--produce" and sys.argv[2] in ("1","2"))
        run(int(sys.argv[2]),*sys.argv[3:])
    except Exception as exc:
        if len(sys.argv)==7:
            if isinstance(exc,sqlite3.Error):trace(sys.argv[4],"role_slot_sqlite_error")
            elif isinstance(exc,OSError):trace(sys.argv[4],"role_os_error")
            elif isinstance(exc,(TypeError,KeyError,IndexError)):trace(sys.argv[4],"role_role_shape_error")
            trace(sys.argv[4],"role_refused")
        print("STAGE4_DURABLE_ROLE_PRODUCER_HOLD",flush=True);raise SystemExit(75) from None
