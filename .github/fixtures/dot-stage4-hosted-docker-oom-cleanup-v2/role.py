"""Disposable GitHub-hosted Docker/OOM proof role. Synthetic only.
Only the once-created exact scratch CID can be operated."""
import ctypes
import json
import os
import re
import stat
import subprocess
import sys
import time

HEX=re.compile("[a-f0-9]{64}\\Z")
INV=re.compile("[a-f0-9]{32}\\Z")
ROOT=re.compile("/var/tmp/stage4-oom-hosted-[a-zA-Z0-9]{8,20}\\Z")
D=("/usr/bin/docker","--host","unix:///var/run/docker.sock")
E={"PATH":"/usr/bin:/bin","LANG":"C","HOME":"/nonexistent"}
class Hold(ValueError):
    pass
def need(test):
    if not test:raise Hold("synthetic_fixture_role_refused")
def canon(x):
    return (json.dumps(x,ensure_ascii=True,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()
def call(root,*args,cap=8192,end=4):
    p=subprocess.run((*D,"--config",root,*args),env=E,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,timeout=end)
    need(p.returncode==0 and len(p.stdout)<=cap)
    return p.stdout
def once(fd,name,v):
    need(name in ("started.json","container-start-claim.json","typed-oom.json","natural-execstop.json","cleanup-contended.json"))
    b=canon(v);need(0<len(b)<=2048)
    f=os.open(".",os.O_WRONLY|os.O_TMPFILE|os.O_CLOEXEC,0o400,dir_fd=fd)
    with os.fdopen(f,"wb") as w:
        os.fchmod(f,0o400);w.write(b);w.flush();os.fsync(f);s=os.fstat(f)
        link=ctypes.CDLL(None,use_errno=True).linkat
        link.argtypes=(ctypes.c_int,ctypes.c_char_p,ctypes.c_int,ctypes.c_char_p,ctypes.c_int)
        link.restype=ctypes.c_int
        need(s.st_nlink==0 and link(f,b"",fd,name.encode("ascii"),0x1000)==0)
        os.fsync(f);os.fsync(fd)
        need(read(fd,name)==v)
def read(fd,name):
    f=os.open(name,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC|os.O_NONBLOCK,dir_fd=fd)
    with os.fdopen(f,"rb") as h:
        a=os.fstat(f);b=h.read(2049);q=json.loads(b);n=os.fstat(f)
        need(stat.S_ISREG(a.st_mode) and a.st_uid==a.st_gid==0 and a.st_nlink==1 and stat.S_IMODE(a.st_mode)==0o400 and
             0<len(b)<=2048 and a.st_size==len(b) and canon(q)==b and
             (a.st_dev,a.st_ino,a.st_ctime_ns)==(n.st_dev,n.st_ino,n.st_ctime_ns))
        return q
def shape(root,cid):
    q=json.loads(call(root,"container","inspect","--format","{{json .}}",cid,cap=65536))
    h=q["HostConfig"]
    need(q["Id"]==cid and q["Config"]["Labels"]=={"dot.synthetic-stage4-oom":"fixture-only-v1"} and
         h["NetworkMode"]=="none" and h["RestartPolicy"]=={"Name":"no","MaximumRetryCount":0} and
         type(h["Memory"])is type(h["MemorySwap"])is int and h["Memory"]==h["MemorySwap"]==33554432 and
         h["ReadonlyRootfs"] is True and not h["Privileged"] and not q["Mounts"] and not h["PortBindings"] and
         type(q["RestartCount"])is int and q["RestartCount"]==0 and
         len(q["Config"]["Entrypoint"])==1 and q["Config"]["Entrypoint"][0]=="/synthetic-oom-fixture")
    return q
def held(root,fd):
    a=os.fstat(fd);b=os.stat(root,follow_symlinks=False)
    need(stat.S_ISDIR(a.st_mode) and a.st_uid==a.st_gid==0 and stat.S_IMODE(a.st_mode)==0o700 and (a.st_dev,a.st_ino)==(b.st_dev,b.st_ino))
def work(args):
    # Success here models the proposed guarded candidate-only exit, not the original stock exit-75 wait.
    need(os.geteuid()==os.getegid()==0 and len(args)==3 and args[0] in ("fixture-run","fixture-stop") and
         ROOT.fullmatch(args[1]) and HEX.fullmatch(args[2]))
    mode,root,cid=args
    who=os.environ.get("INVOCATION_ID","")
    need(INV.fullmatch(who) and int(who,16)>0)
    fd=os.open(root,os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW|os.O_CLOEXEC)
    try:
        held(root,fd)
        owner=read(fd,"target.json")
        need(type(owner)is dict and set(owner)=={"cid"} and owner["cid"]==cid)
        if mode=="fixture-run":
            # Any PID1 retry is inert before any real Engine action. Controller
            # still refuses replacement InvocationID, even if this exits 0.
            try:read(fd,"container-start-claim.json")
            except FileNotFoundError:pass
            else:return
            q=shape(root,cid);s=q["State"]
            need(s["Status"]=="created" and type(s["Pid"])is int and s["Pid"]==0 and s["OOMKilled"] is False)
            once(fd,"container-start-claim.json",dict(actor=who,pid=os.getpid(),cid=cid,mono=time.monotonic_ns()))
            need(call(root,"container","start",cid)==cid.encode()+b"\n")
            s=shape(root,cid)["State"]
            need(s["Status"]=="running" and s["Running"] is True and type(s["Pid"])is int and s["Pid"]>1)
            once(fd,"started.json",dict(actor=who,pid=os.getpid(),cid=cid,containerPid=s["Pid"],mono=time.monotonic_ns()))
            # After the controller makes its typed JobRemoved and real memory
            # cgroup observations, only the one fixture signal can release it.
            result=call(root,"container","wait",cid,end=28)
            clos=shape(root,cid)["State"]
            need(result==b"137\n" and clos["Status"]=="exited" and clos["Running"] is False and
                 clos["OOMKilled"] is True and type(clos["ExitCode"])is type(clos["Pid"])is int and
                 clos["ExitCode"]==137 and clos["Pid"]==0 and clos["StartedAt"]==s["StartedAt"] and
                 clos["FinishedAt"]>clos["StartedAt"])
            once(fd,"typed-oom.json",dict(actor=who,pid=os.getpid(),cid=cid,started=clos["StartedAt"],
                 finished=clos["FinishedAt"],observedMono=time.monotonic_ns()))
            return
        note=read(fd,"typed-oom.json")
        s=shape(root,cid)["State"]
        need(note["actor"]==who and note["cid"]==cid and s["Status"]=="exited" and s["OOMKilled"] is True and
             type(s["Pid"])is int and s["Pid"]==0 and (s["StartedAt"],s["FinishedAt"])==(note["started"],note["finished"]))
        # No Docker mutation here. Only the same private fixture's two
        # FLOCKs, optionally contended by the fixture controller.
        import fcntl
        handles=[];contended=False
        try:
            for leaf in ("deploy.lock","background.lock"):
                h=os.open(leaf,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC,dir_fd=fd);handles.append(h)
                st=os.fstat(h)
                need(stat.S_ISREG(st.st_mode) and st.st_uid==st.st_gid==0 and st.st_nlink==1 and stat.S_IMODE(st.st_mode)==0o400)
                stop=time.monotonic_ns()+2_000_000_000
                for _ in range(40):
                    try:fcntl.flock(h,fcntl.LOCK_EX|fcntl.LOCK_NB);break
                    except BlockingIOError:
                        need(time.monotonic_ns()<stop)
                        if leaf=="deploy.lock" and not contended:
                            once(fd,"cleanup-contended.json",dict(actor=who,jobPid=os.getpid(),cid=cid,mono=time.monotonic_ns()))
                            contended=True
                        time.sleep(.05)
                else:raise Hold("fixture_lock_pair_not_released")
            held(root,fd)
            once(fd,"natural-execstop.json",dict(actor=who,jobPid=os.getpid(),cid=cid,mono=time.monotonic_ns()))
        finally:
            for h in reversed(handles):os.close(h)
    finally:os.close(fd)
if __name__=="__main__":
    try:work(sys.argv[1:])
    except (ValueError,TypeError,KeyError,OSError,subprocess.SubprocessError) as e:
        print("PRIVATE_STAGE4_OOM_FIXTURE_ROLE_HOLD",file=sys.stderr)
        raise SystemExit(75) from None
