"""Frozen source draft: one isolated Ubuntu-hosted diagnostic, never run on
VPS. Requires separate authorization and approved opened-only non-main lane.
No images from network, no site, Caddy, scanner, production data or secrets."""
import contextlib
import ctypes as C
import fcntl
import hashlib
import json
import os
import re
import selectors
import shutil
import stat
import subprocess as sp
import sys
import tarfile
import time
from pathlib import Path

S=10**9
HEAD="dot-ci-stage4-hosted-docker-oom-cleanup-v2"
BASE="dot-ci-systemd-base-744343a9"
ID=re.compile("[a-f0-9]{64}\\Z")
ROLE="959804cce1655bba1a152724f74a80e7cbbbc181c41e56a53aeef688a64166f1"
C_SOURCE="bee8c44e2bf4c3218f192712aa36c0d5314be0183527032be19707410d769ef3"
BUS="e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23"
D=("/usr/bin/docker","--host","unix:///var/run/docker.sock")
E={"PATH":"/usr/bin:/bin","LANG":"C","HOME":"/nonexistent"}
P=C.c_void_p
DEST=b"org.freedesktop.systemd1"; ROOT=b"/org/freedesktop/systemd1"; MGR=DEST+b".Manager"
STEP="pinned_runner_preflight"
class Hold(ValueError):
    pass
def need(test):
    if not test:raise Hold("bounded_fixture_precondition")
def execute(*args,codes=(0,),cap=8192,end=5,stdin=None):
    need(type(cap)is int and 0<cap<=65536 and type(end)is int and 0<end<=15)
    p=sp.Popen(args,env=E,stdin=stdin if stdin is not None else sp.DEVNULL,stdout=sp.PIPE,stderr=sp.DEVNULL)
    deadline=time.monotonic()+end
    got=bytearray()
    try:
        os.set_blocking(p.stdout.fileno(),False)
        with selectors.DefaultSelector() as sel:
            sel.register(p.stdout,selectors.EVENT_READ)
            while True:
                left=deadline-time.monotonic()
                need(left>0 and sel.select(left))
                b=os.read(p.stdout.fileno(),min(4096,cap+1-len(got)))
                if not b:break
                got.extend(b)
                need(len(got)<=cap)
        need(p.wait(timeout=max(.001,deadline-time.monotonic())) in codes)
        return bytes(got)
    finally:
        if p.poll() is None:
            # Kill only this disposable CLI. A possibly accepted Engine or
            # manager operation remains observe-only, never repeated.
            p.kill()
            with contextlib.suppress(sp.TimeoutExpired):p.wait(timeout=1)
        p.stdout.close()
def exact(path,w,r):
    a=path.read_bytes()
    need(0<len(a)<=r and hashlib.sha256(a).hexdigest()==w)
    return a
def read(fd,name):
    f=os.open(name,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC|os.O_NONBLOCK,dir_fd=fd)
    with os.fdopen(f,"rb") as h:
        s=os.fstat(f);b=h.read(2049);q=json.loads(b);n=os.fstat(f)
        need(stat.S_ISREG(s.st_mode) and s.st_uid==s.st_gid==0 and s.st_nlink==1 and stat.S_IMODE(s.st_mode)==0o400 and
             0<len(b)<=2048 and s.st_size==len(b) and (s.st_dev,s.st_ino,s.st_ctime_ns)==(n.st_dev,n.st_ino,n.st_ctime_ns) and
             b==(json.dumps(q,ensure_ascii=True,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode())
        return q
def private_new(path,bs,mode=0o400):
    fd=os.open(path,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW|os.O_CLOEXEC,mode)
    with os.fdopen(fd,"wb") as w:
        os.fchmod(w.fileno(),mode);w.write(bs);w.flush();os.fsync(w.fileno())
def wait_until(readback,monotonic):
    for _ in range(600):
        need(time.monotonic_ns()<monotonic)
        x=readback()
        if x is not None:return x
        time.sleep(.025)
    raise Hold("fixture_deadline")
def reserved_rows(unit):
    o=execute("/usr/bin/busctl","--system","--no-pager","--auto-start=no","--allow-interactive-authorization=no","--timeout=3",
         "--json=short","call",DEST.decode(),ROOT.decode(),MGR.decode(),"ListUnitsByPatterns","asas","0","1",unit,cap=2048)
    q=json.loads(o);need(q["type"]=="a(ssssssouso)" and type(q["data"])is list and len(q["data"])==1)
    return q["data"][0]
def props(path,s,typ):
    q=json.loads(execute("/usr/bin/busctl","--system","--no-pager","--auto-start=no","--allow-interactive-authorization=no","--timeout=3",
         "--json=short","get-property",DEST.decode(),path,DEST.decode()+".Service",s))
    need(type(q)is dict and set(q)=={"type","data"} and q["type"]==typ)
    return q["data"]

def start_transient(bus,unit,root,cid):
    a=bus.api;m=P();reply=P()
    for name,args in dict(sd_bus_message_open_container=(P,C.c_char,C.c_char_p),sd_bus_message_close_container=(P,)).items():
        f=getattr(a,name);f.argtypes=args;f.restype=C.c_int
    def op(k,s):
        need(a.sd_bus_message_open_container(m,k,s)>=0)
    def close():
        need(a.sd_bus_message_close_container(m)>=0)
    def val(k,x):
        if k==b"s":r=C.c_char_p(x);p=C.cast(r,P)
        elif k==b"b":r=C.c_int(int(x));p=C.cast(C.byref(r),P)
        else:
            need(k==b"t");r=C.c_uint64(x);p=C.cast(C.byref(r),P)
        need(a.sd_bus_message_append_basic(m,k,p)>=0)
    try:
        need(a.sd_bus_message_new_method_call(bus.b,C.byref(m),DEST,ROOT,MGR,b"StartTransientUnit")>=0 and m and
             a.sd_bus_message_set_auto_start(m,0)>=0 and a.sd_bus_message_set_allow_interactive_authorization(m,0)>=0)
        val(b"s",unit);val(b"s",b"fail");op(b"a",b"(sv)")
        for f,k,v in ((b"Description",b"s",b"Disposable fixture only"),
            (b"Type",b"s",b"exec"),(b"Restart",b"s",b"on-failure"),(b"RestartUSec",b"t",5_000_000),
            (b"TimeoutStartUSec",b"t",8_000_000),(b"TimeoutStopUSec",b"t",8_000_000),(b"RuntimeMaxUSec",b"t",45_000_000),
            (b"NoNewPrivileges",b"b",True),(b"PrivateNetwork",b"b",True)):
            op(b"r",b"sv");val(b"s",f);op(b"v",k);val(k,v);close();close()
        py=b"/usr/bin/python3"
        for k,arg in ((b"ExecStart",b"fixture-run"),(b"ExecStop",b"fixture-stop")):
            op(b"r",b"sv");val(b"s",k);op(b"v",b"a(sasb)");op(b"a",b"(sasb)");op(b"r",b"sasb")
            val(b"s",py);op(b"a",b"s")
            for v in (py,b"-I",b"-B",os.fsencode(root+"/role.py"),arg,os.fsencode(root),cid.encode("ascii")):val(b"s",v)
            close();val(b"b",False);close();close();close();close()
        close();op(b"a",b"(sa(sv))");close()
        need(a.sd_bus_call(bus.b,m,3_000_000,None,C.byref(reply))>=0 and reply)
        path=bus.read(reply,b"o")
        need(a.sd_bus_message_at_end(reply,1)>0 and re.fullmatch(rb"/org/freedesktop/systemd1/job/[1-9][0-9]{0,9}",path))
        return path
    finally:
        if reply:a.sd_bus_message_unref(reply)
        if m:a.sd_bus_message_unref(m)

def run(base):
    global STEP
    expected=dict(GITHUB_ACTIONS="true",RUNNER_ENVIRONMENT="github-hosted",RUNNER_OS="Linux",GITHUB_REPOSITORY="Namsr/tarkov-stats",
                 GITHUB_EVENT_NAME="pull_request",GITHUB_RUN_ATTEMPT="1",GITHUB_HEAD_REF=HEAD,GITHUB_BASE_REF=BASE)
    need(sys.argv[1:]==["--one-disposable-hosted-oom"] and all(os.environ.get(k)==v for k,v in expected.items()) and
         os.geteuid()==os.getegid()==0 and os.uname().machine=="x86_64" and
         Path("/proc/1/comm").read_bytes()==b"systemd\n" and
         execute("/usr/bin/systemctl","--version").splitlines()[0].startswith(b"systemd 255 "))
    s=os.stat("/run/docker.sock",follow_symlinks=False)
    need(stat.S_ISSOCK(s.st_mode) and s.st_uid==0 and
         all(k in Path("/sys/fs/cgroup/cgroup.controllers").read_text().split() for k in ("memory","pids")))
    info=execute(*D,"info","--format","{{.OSType}}|{{.CgroupVersion}}")
    need(info==b"linux|2\n")
    match=re.search(rb"^MemAvailable:\s+([0-9]+)\s+kB$",Path("/proc/meminfo").read_bytes(),re.M)
    need(match is not None and int(match[1])>=1048576)
    c=exact(base/"worker.c",C_SOURCE,8192); role=exact(base/"role.py",ROLE,16384)
    br=exact(base/"held.py",BUS,16384)
    buslib={"__name__":"fixed_typed_bus_fixture"}
    exec(compile(br,"fixed_typed_bus_fixture","exec"),buslib)
    suffix=os.urandom(8).hex()
    need(re.fullmatch("[a-f0-9]{16}",suffix))
    root="/var/tmp/stage4-oom-hosted-"+suffix
    os.mkdir(root,0o700)
    start=time.monotonic_ns();deadline=start+75*S
    uname="dot-stage4-oom-lab-"+suffix+".service";unit=uname.encode()
    tag="dot-stage4-oom-fixture:"+suffix
    cname="dot-stage4-oom-candidate-"+suffix
    image=cid=None;bus=None;unit_owned=False;ref=False;fd=None;passed=False;natural_done=False
    def docker(*args,**kw):
        return execute(*D,"--config",root,*args,**kw)
    try:
        STEP="private_fixture_build"
        fd=os.open(root,os.O_DIRECTORY|os.O_NOFOLLOW|os.O_RDONLY|os.O_CLOEXEC)
        need(not reserved_rows(uname) and not docker("image","ls","--filter","reference="+tag,"--format","{{.ID}}").strip() and
             not docker("container","ls","--all","--filter","name=^/"+cname+"$","--format","{{.ID}}").strip())
        for n in ("deploy.lock","background.lock","data.lock"):private_new(root+"/"+n,b"lock\n",0o400)
        private_new(root+"/worker.c",c);private_new(root+"/role.py",role)
        execute("/usr/bin/cc","-std=c17","-Wall","-Wextra","-Werror","-O2","-static","-Wl,--build-id=none",root+"/worker.c","-o",root+"/bin",end=12)
        need((Path(root)/"bin").stat().st_size<=2*1024*1024 and b"INTERP" not in execute("/usr/bin/readelf","-l",root+"/bin"))
        with tarfile.open(root+"/rootfs.tar","x:",format=tarfile.USTAR_FORMAT) as tar:
            q=tarfile.TarInfo("synthetic-oom-fixture");q.size=(Path(root)/"bin").stat().st_size;q.mode=0o555
            with open(root+"/bin","rb") as b:tar.addfile(q,b)
        with open(root+"/rootfs.tar","rb") as t:
            out=docker("image","import","--change",'ENTRYPOINT ["/synthetic-oom-fixture"]',"-",tag,stdin=t,end=8).strip().decode()
        need(re.fullmatch("sha256:[a-f0-9]{64}",out));image=out
        STEP="one_private_container"
        out=docker("container","create","--pull","never","--network","none","--name",cname,"--restart","no","--read-only",
            "--cap-drop","ALL","--security-opt","no-new-privileges","--memory","32m","--memory-swap","32m","--pids-limit","16",
            "--label","dot.synthetic-stage4-oom=fixture-only-v1",image).strip().decode()
        need(ID.fullmatch(out));cid=out
        private_new(root+"/target.json",('{"cid":"'+cid+'"}\n').encode())
        hands=[os.open(n,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC,dir_fd=fd) for n in ("deploy.lock","background.lock","data.lock")]
        try:
            for h in hands:fcntl.flock(h,fcntl.LOCK_EX|fcntl.LOCK_NB)
            STEP="one_transient_fixture_acceptance"
            bus=buslib["Bus"]()
            bus.watch(unit)
            job=start_transient(bus,unit,root,cid);unit_owned=True
            bus.method(b"RefUnit",unit);ref=True
            path=bus.method(b"GetUnit",unit,returns=b"o")
            up=lambda k,t:bus.prop(path,b"Unit",k,t); sv=lambda k,t:bus.prop(path,b"Service",k,t)
            need(up(b"Id",b"s")==unit and sv(b"Type",b"s")==b"exec" and sv(b"Restart",b"s")==b"on-failure")
            need(bus.wait(job,int(job.rsplit(b"/",1)[1]),min(deadline,time.monotonic_ns()+6*S))==b"done")
            actor=up(b"InvocationID",b"ay");mp=sv(b"MainPID",b"u");nr=sv(b"NRestarts",b"u")
            need(len(actor)==16 and any(actor) and mp>1 and nr==0 and up(b"Job",b"(uo)")== (0,b"/"))
            def maybe(name):
                try:return read(fd,name)
                except FileNotFoundError:return None
            a=wait_until(lambda:maybe("started.json"),min(deadline,time.monotonic_ns()+6*S))
            need((a["actor"],a["pid"],a["cid"])==(actor.hex(),mp,cid))
            p=a["containerPid"];need(type(p)is int and p>1)
            raw=Path("/proc/"+str(p)+"/cgroup").read_text()
            group=re.fullmatch(r"0::(/(?:system\.slice/docker-"+cid+r"\.scope|docker/"+cid+r"))\n",raw)
            need(group is not None)
            cg=Path("/sys/fs/cgroup"+group[1])
            need((cg/"memory.max").read_bytes()==b"33554432\n" and (cg/"memory.swap.max").read_bytes()==b"0\n")
            wait_until(lambda:True if docker("container","logs","--tail","2",cid)==b"SYNTHETIC_OOM_WORKER_READY\n" else None,
                        min(deadline,time.monotonic_ns()+3*S))
            STEP="real_kernel_oom"
            since=time.time_ns()
            need(docker("container","kill","--signal","USR1",cid)==cid.encode()+b"\n")
            o=wait_until(lambda:maybe("typed-oom.json"),min(deadline,time.monotonic_ns()+5*S))
            need((o["actor"],o["pid"],o["cid"])==(actor.hex(),mp,cid))
            # The real ExecStop cannot complete while this exact private pair
            # is still held; original data lease remains under the fixture parent.
            STEP="natural_execstop_held_pair"
            def waiter():
                need(up(b"InvocationID",b"ay")==actor and sv(b"NRestarts",b"u")==nr)
                ctl=sv(b"ControlPID",b"u")
                if ctl>1 and up(b"SubState",b"s")==b"stop":
                    need(maybe("natural-execstop.json") is None)
                    q=maybe("cleanup-contended.json")
                    if q is None:return None
                    need(q["actor"]==actor.hex() and q["cid"]==cid and q["jobPid"]==ctl and
                         type(q["mono"])is int and o["observedMono"]<=q["mono"]<=time.monotonic_ns())
                    return ctl
                return None
            ctl=wait_until(waiter,min(deadline,time.monotonic_ns()+1*S))
            def data_still_fenced():
                f=os.open("data.lock",os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC,dir_fd=fd)
                try:
                    a=os.fstat(f);b=os.fstat(hands[2])
                    need((a.st_dev,a.st_ino)==(b.st_dev,b.st_ino))
                    try:fcntl.flock(f,fcntl.LOCK_EX|fcntl.LOCK_NB)
                    except BlockingIOError:return True
                    return False
                finally:os.close(f)
            need(data_still_fenced() is True)
            release_begin=time.monotonic_ns()//1000
            fcntl.flock(hands[1],fcntl.LOCK_UN);fcntl.flock(hands[0],fcntl.LOCK_UN)
            need(data_still_fenced() is True)
            z=wait_until(lambda:maybe("natural-execstop.json"),min(deadline,time.monotonic_ns()+5*S))
            need(z["actor"]==actor.hex() and z["cid"]==cid and type(z["jobPid"])is int and z["jobPid"]==ctl and z["mono"]>=o["observedMono"])
            def terminal():
                return True if up(b"ActiveState",b"s")==b"inactive" and up(b"SubState",b"s")==b"dead" else None
            wait_until(terminal,min(deadline,time.monotonic_ns()+4*S))
            for h in hands[:2]:fcntl.flock(h,fcntl.LOCK_EX|fcntl.LOCK_NB)
            STEP="terminal_exact_same_invocation"
            need(data_still_fenced() is True)
            need(up(b"InvocationID",b"ay")==actor and sv(b"MainPID",b"u")==sv(b"ControlPID",b"u")==0 and sv(b"NRestarts",b"u")==nr and
                 sv(b"Result",b"s")==b"success" and up(b"Job",b"(uo)")== (0,b"/"))
            ar=props(path.decode(),"ExecStartEx","a(sasasttttuii)")
            st=props(path.decode(),"ExecStopEx","a(sasasttttuii)")
            need(type(ar)is type(st)is list and len(ar)==len(st)==1)
            x,y=ar[0],st[0]
            args=lambda mode:["/usr/bin/python3","-I","-B",root+"/role.py",mode,root,cid]
            exact_exec=lambda e,mode,pid:(type(e)is list and len(e)==10 and e[:3]==["/usr/bin/python3",args(mode),[]] and
                 all(type(q)is int for q in e[3:]) and 0<e[3]<=e[5] and 0<e[4]<=e[6] and e[7:]==[pid,1,0])
            need(exact_exec(x,"fixture-run",mp) and exact_exec(y,"fixture-stop",z["jobPid"]) and x[6]<=y[4]<=y[6] and release_begin<=y[6]<=time.monotonic_ns()//1000 and
                 up(b"InvocationID",b"ay")==actor and props(path.decode(),"ExecStopEx","a(sasasttttuii)")==st)
            natural_done=True
            print("PRIVATE_STAGE4_REAL_OOM_NATURAL_EXECSTOP_VERIFIED",flush=True)
            STEP="real_engine_oom_history"
            until=time.time_ns()+300_000_000
            f=lambda n:f"{n//S}.{n%S:09d}"
            q=docker("events","--filter","container="+cid,"--filter","type=container","--filter","event=oom","--since",f(since),
                     "--until",f(until),"--format","{{json .}}",end=3)
            seq=[json.loads(line) for line in q.splitlines()]
            need(len(seq)==1 and seq[0]["Action"]=="oom" and seq[0]["Actor"]["ID"]==cid and
                 type(seq[0]["timeNano"])is int and since<=seq[0]["timeNano"]<=until)
            print("PRIVATE_STAGE4_REAL_OOM_EVENT_VERIFIED",flush=True)
            STEP="terminal_exact_engine_readback"
            final=json.loads(docker("container","inspect","--format","{{json .}}",cid,cap=65536))
            st0=final["State"]
            need(final["Id"]==cid and final["Image"]==image and type(final["RestartCount"])is int and final["RestartCount"]==0 and
                 st0["Status"]=="exited" and st0["Running"] is False and st0["OOMKilled"] is True and
                 type(st0["ExitCode"])is type(st0["Pid"])is int and st0["ExitCode"]==137 and st0["Pid"]==0 and
                 (st0["StartedAt"],st0["FinishedAt"])==(o["started"],o["finished"]))
            passed=True
        finally:
            for h in hands:os.close(h)
    finally:
        cleanup=[]
        def attempt(tag,cb):
            try:cb()
            except (ValueError,TypeError,KeyError,OSError,sp.SubprocessError):cleanup.append(tag)
        # Do not ask systemd to stop an already proven-dead transient after
        # surrendering its only RefUnit: its disappearance is normal cleanup.
        def unit_dead_or_gone(allow_gone):
            rows=reserved_rows(uname)
            if not rows:
                need(allow_gone)
                return
            need(type(rows)is list and len(rows)==1 and type(rows[0])is list and len(rows[0])==10)
            row=rows[0]
            need(row[0]==uname and row[3:5]==["inactive","dead"] and type(row[7])is int and row[7]==0 and row[9]=="/")
            if natural_done:
                need(row[6]==path.decode("ascii"))
        if unit_owned:
            def unit_stop():
                if natural_done:
                    need(bus is not None and ref and up(b"InvocationID",b"ay")==actor and
                         sv(b"MainPID",b"u")==sv(b"ControlPID",b"u")==0)
                    unit_dead_or_gone(False)
                else:
                    execute("/usr/bin/systemctl","stop",uname,end=5)
                    unit_dead_or_gone(True)
            attempt("unit",unit_stop)
        if bus is not None and ref:
            attempt("reference",lambda:bus.method(b"UnrefUnit",unit))
            if natural_done and "unit" not in cleanup and "reference" not in cleanup:
                attempt("unit_after_unref",lambda:unit_dead_or_gone(True))
        if bus is not None:bus.close()
        if fd is not None:os.close(fd)
        # Only exact fixture identities are eligible for cleanup; never sweep.
        if cid is not None:
            def discard_container():
                q=json.loads(docker("container","inspect","--format","{{json .}}",cid,cap=65536))
                need(q["Id"]==cid and q["Image"]==image and q["Config"]["Labels"]=={"dot.synthetic-stage4-oom":"fixture-only-v1"})
                if q["State"]["Running"] is True:docker("container","stop","-t","1",cid,end=4)
                need(docker("container","rm",cid,end=4)==cid.encode()+b"\n")
                need(not docker("container","ls","--all","--filter","id="+cid,"--format","{{.ID}}").strip())
            attempt("container",discard_container)
        if image is not None:
            def discard_image():
                need(docker("image","inspect","--format","{{.Id}}",tag).strip().decode()==image)
                docker("image","rm",tag,end=4)
                need(not docker("image","ls","--filter","reference="+tag,"--format","{{.ID}}").strip())
            attempt("image",discard_image)
        attempt("workspace",lambda:shutil.rmtree(root))
        if cleanup:
            print("PRIVATE_STAGE4_REAL_OOM_CLEANUP_INCOMPLETE:"+",".join(cleanup),file=sys.stderr,flush=True)
            if passed:
                STEP="fixture_cleanup"
                raise Hold("fixture_cleanup_not_verified")
    need(passed)
    print("PRIVATE_STAGE4_REAL_OOM_PROPOSED_CLEAN_EXIT_AND_SAME_NATURAL_EXECSTOP_PASS",flush=True)

if __name__=="__main__":
    try:run(Path(__file__).parent)
    except (ValueError,TypeError,KeyError,OSError,sp.SubprocessError) as e:
        print("PRIVATE_STAGE4_REAL_OOM_HOLD:"+STEP,file=sys.stderr,flush=True)
        raise SystemExit(75) from None
