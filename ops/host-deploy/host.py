#!/usr/bin/python3
"""Root-owned deployer. Never executes code from an archive as root or installs repo-provided hooks."""
import contextlib
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.parse
import urllib.request
import zipfile

BASE = Path("/opt/tarkovstats-host/web-releases")
ORIGINAL = Path("/opt/tarkovstats-host/app")
QUEUE = Path("/var/spool/tarkovstats-web-release")
LOCK = Path("/run/lock/tarkovstats-deploy.lock")
APP_CONFIG = Path("/etc/tarkovstats-app-v3-live.json")
APP_APPROVAL = Path("/run/tarkovstats-app-v3-launch/approval.json")
REPO = "Namsr/tarkov-stats"
REPO_ID = 1271225508
BUILD_ID = 456961501
UNITS = ("tarkovstats-host-admission.service", "tarkovstats-host-web.service")
LIMIT = 150 << 20
SHA = re.compile("[0-9a-f]{40}")
class Deferred(Exception): pass
class Invalid(Exception): pass
def check(ok, why):
    if not ok: raise Invalid(why)

def metadata(path):
    req = urllib.request.Request("https://api.github.com/repos/"+REPO+"/"+path,
                                     headers={"User-Agent":"TarkovStats-native-deploy", "Accept":"application/vnd.github+json"})
    with urllib.request.urlopen(req,timeout=12) as res:
        data=res.read(2<<20)
        check(len(data)<2<<20, "oversize GitHub metadata")
        return json.loads(data)

def validate(ids):
    run,attempt,artifact=ids
    a=metadata(f"actions/artifacts/{artifact}")
    r=metadata(f"actions/runs/{run}/attempts/{attempt}")
    sha=r["head_sha"]
    check(SHA.fullmatch(sha) and r["id"]==run and r["run_attempt"]==attempt and
          r["workflow_id"]==BUILD_ID and r["path"]==".github/workflows/rust-site-archive.yml" and
          r["head_branch"]=="main" and r["event"] in ("push","workflow_dispatch") and
          r["repository"]["id"]==r["head_repository"]["id"]==REPO_ID, "untrusted build")
    if r["status"]!="completed": raise Deferred("build has not completed")
    check(r["conclusion"]=="success", "unsuccessful build")
    w=a["workflow_run"]
    check(w["id"]==run and w["head_sha"]==sha and w["head_branch"]=="main" and
          w["repository_id"]==w["head_repository_id"]==REPO_ID and
          a["id"]==artifact and not a["expired"] and
          a["name"]==f"rust-site-linux-x86_64-{sha}-{run}-{attempt}" and
          re.fullmatch("sha256:[0-9a-f]{64}",a["digest"]), "artifact does not match trusted run")
    check(metadata("git/ref/heads/main")["object"]["sha"]==sha, "superseded main")
    v=metadata(f"actions/workflows/vps-image.yml/runs?branch=main&event=push&head_sha={sha}&per_page=3")["workflow_runs"]
    if not v: raise Deferred("no main quality run yet")
    jobs=metadata(f"actions/runs/{v[0]['id']}/jobs?per_page=100")["jobs"]
    gate=[j for j in jobs if j["name"]=="Quality checks (Node 22)"]
    if not gate or gate[0]["status"]!="completed": raise Deferred("waiting for main quality checks")
    check(len(gate)==1 and gate[0]["conclusion"]=="success","main quality checks did not pass")
    return sha,a["digest"].removeprefix("sha256:"),a["size_in_bytes"]

def extract(raw,sha,dest):
    archive=f"tarkovstats-{sha}-linux-x86_64.tar.gz"
    with zipfile.ZipFile(io.BytesIO(raw)) as z:
        check(len(z.infolist())==2 and set(z.namelist())=={archive,archive+".sha256"}, "archive envelope")
        check(0<z.getinfo(archive).file_size<=LIMIT and z.getinfo(archive+".sha256").file_size<256, "archive size")
        body=z.read(archive)
        check(z.read(archive+".sha256").decode().split()==[hashlib.sha256(body).hexdigest(),archive], "inner checksum")
    names=set()
    total=0
    with tarfile.open(fileobj=io.BytesIO(body),mode="r|gz") as t:
        for member in t:
            n=member.name
            p=PurePosixPath(n)
            check(member.type in (tarfile.REGTYPE,tarfile.AREGTYPE) and not member.sparse and
                  len(n)<=256 and re.fullmatch(r"[a-zA-Z0-9_./-]+",n) and str(p)==n and
                  not p.is_absolute() and ".." not in p.parts and n not in names and len(names)<300,
                  "non-regular, repeated or unsafe release member")
            check(n in ("REVISION","SHA256SUMS","bin/tarkov-backend","bin/tarkov-cohort-worker","bin/tarkov-leaderboard") or
                  n.startswith(("assets/axis-ocr/","native/","public/_rust/","licenses/")),"unexpected release member")
            check(0<member.size<=96<<20, "member too large")
            total+=member.size
            check(total<=420<<20,"expanded release too large")
            names.add(n)
            target=dest / (p.name if n.startswith("bin/") else n)
            target.parent.mkdir(parents=True,exist_ok=True)
            with target.open("xb") as out: shutil.copyfileobj(t.extractfile(member),out)
            target.chmod(0o755 if n.startswith("bin/") else 0o644)
    check({"bin/tarkov-backend","bin/tarkov-cohort-worker","REVISION","public/_rust/client/home/manifest.json"}<=names
          and (dest/"REVISION").read_text().strip()==sha,"incomplete or incorrect revision")
    # This file cannot come from an archive. Only the trusted host writes it
    # after checking the workflow, commit, quality gate and artifact digest.
    with (dest/".host-release.json").open("x", encoding="ascii") as f:
        json.dump({"revision":sha,"binary_sha256":hashlib.sha256((dest/"tarkov-backend").read_bytes()).hexdigest()},f)
    (dest/".host-release.json").chmod(0o644)

def app_archive_release():
    # The independent retention and archive services still run this binary
    # when the web site advances. A bad pin must defer cleanup, not promotion.
    try:
        raw=APP_CONFIG.read_bytes()
    except FileNotFoundError:
        return None
    try:
        binary=Path(json.loads(raw)["binary"])
        if binary.name=="tarkov-backend" and binary.parent.parent==BASE and SHA.fullmatch(binary.parent.name):
            return binary.parent
    except (ValueError,TypeError,KeyError):
        pass
    raise OSError("invalid APP archive pin")

def verify_app_intake():
    # The direct listener must reject a missing proxy credential before
    # processing the body. An absent route (404) means intake was lost.
    if not APP_APPROVAL.is_file():return
    req=urllib.request.Request("http://127.0.0.1:3001/api/app/v3/register",data=b"")
    opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(req,timeout=3):pass
    except urllib.error.HTTPError as error:
        with error:
            if error.code==403:return
    raise Invalid("APP intake unavailable or proxy check failed")

def state(name,data):
    p=BASE/(name+".tmp")
    with p.open("w") as f:
        json.dump(data,f);f.flush();os.fsync(f.fileno())
    os.replace(p,BASE/name)
    syncdir(BASE)

def syncdir(path):
    fd=os.open(path,os.O_DIRECTORY)
    try: os.fsync(fd)
    finally: os.close(fd)

def allowed(p):
    return p==ORIGINAL or p.parent==BASE and SHA.fullmatch(p.name)
def point(target):
    check(allowed(target) and target.is_dir() and not target.is_symlink(),"invalid release target")
    p=BASE/"link.tmp";p.unlink(missing_ok=True);p.symlink_to(target,target_is_directory=True)
    os.replace(p,BASE/"current");syncdir(BASE)

def run(*args,timeout=40):
    return subprocess.check_output(args,timeout=timeout,text=True).strip()

def fetch(url,cap):
    req=urllib.request.Request(url,headers={"Cache-Control":"no-cache","User-Agent":"TarkovStats-native-deploy"})
    with urllib.request.urlopen(req,timeout=5) as r:
        check(r.status==200 and r.geturl()==url,"unexpected probe response")
        data=r.read(cap+1);check(len(data)<=cap,"oversize probe")
        return data

def google_entry():
    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self,*a): return None
    try:urllib.request.build_opener(NoRedirect).open("http://127.0.0.1:3001/api/auth/google",timeout=6)
    except urllib.error.HTTPError as e:
        with e:
            u=urllib.parse.urlsplit(e.headers.get("Location",""))
            check(e.code in (302,307) and u.hostname=="accounts.google.com" and
                  urllib.parse.parse_qs(u.query).get("redirect_uri")==["https://tarkovstats.ru/api/auth/google/callback"],
                  "OAuth entry or canonical callback unavailable")
        return
    raise Invalid("Google entry did not redirect")

def verify(target):
    for unit in UNITS:
        check(run("systemctl","is-active",unit)=="active","inactive service")
        pid=int(run("systemctl","show","--value","-p","MainPID",unit))
        check(pid>1 and os.path.samefile(f"/proc/{pid}/exe",target/"tarkov-backend"),"wrong running executable")
    pid=int(run("systemctl","show","--value","-p","MainPID",UNITS[-1]))
    for name in ("players.db","leaderboards.db","progression.db"):
        check(os.path.samefile(f"/proc/{pid}/root/data/{name}","/var/lib/tarkovstats/players/"+name),"missing production DB mount: "+name)
    origin="http://127.0.0.1:3001"
    board=json.loads(fetch(origin+"/api/leaderboard?mode=regular&sort=primary&dir=desc&limit=5",2<<20))
    check(len(board.get("top",[]))==5,"homepage leaderboard has no rows")
    showcase=json.loads(fetch(origin+"/api/home/showcase",512<<10))
    aids=showcase.get("aids") or [8008486,7325281]
    check(type(aids[0]) is int and aids[0]>0,"invalid showcase")
    player=json.loads(fetch(origin+f"/api/player/profile?aid={aids[0]}&mode=regular&allowStaleRisk=1",8<<20))
    check(player.get("identity",{}).get("aid")==aids[0],"homepage profile has no data")
    for origin in ("http://127.0.0.1:3001","https://tarkovstats.ru","https://tarkovstats.online"):
        check(json.loads(fetch(origin+"/healthz",2048))=={"service":"rust-api","status":"ok"},"healthz mismatch")
    google_entry()
    for page,path in (("home","/"),("leaderboard","/leaderboard"),("player","/player/pve/101")):
        d=target/"public/_rust/client"/page
        key=json.loads((d/"manifest.json").read_bytes())["hash"]
        check(re.fullmatch("[0-9a-f]{64}",key),"bad asset manifest")
        asset=f"/_rust/client/{page}/{key}/{page}.js"
        origin="http://127.0.0.1:3001"
        check(asset.encode() in fetch(origin+path,4<<20),"HTML references wrong build: "+page)
        check(fetch(origin+asset,8<<20)==(d/key/(page+".js")).read_bytes(),"asset mismatch: "+page)

def checked_restart(target):
    run("systemctl","restart",*UNITS,timeout=100)
    for i in range(6):
        try:
            verify(target)
            verify_app_intake()
            return
        except Exception:
            if i==5: raise
            time.sleep(2)

def restore(tx):
    prev=Path(tx["previous"])
    point(prev);checked_restart(prev)
    state("last-rollback.json",tx)
    (BASE/"pending.json").unlink();syncdir(BASE)
    print("Rolled back; previous executable and both public domains verified",flush=True)

def promote(sha):
    old=(BASE/"current").resolve(strict=True)
    check(allowed(old),"unknown current release")
    new=BASE/sha
    if old==new:
        verify(old);return
    verify(old)
    tx={"previous":str(old),"candidate":sha}
    state("pending.json",tx)
    try:
        point(new);checked_restart(new)
        state("last-success.json",tx)
        (BASE/"pending.json").unlink();syncdir(BASE)
    except BaseException:
        restore(tx)
        raise
    print("Verified native web release "+sha+" on both domains",flush=True)
    # Prune only content-addressed, root-owned release directories created here.
    # Promotion is already committed and verified; cleanup must not report it
    # as a failed promotion or trigger an unnecessary deployment retry.
    try:
        archive=app_archive_release()
        for d in BASE.iterdir():
            if SHA.fullmatch(d.name) and not d.is_symlink() and d.is_dir() and d not in (new,old,archive) and d.stat().st_uid==0:
                shutil.rmtree(d)
    except OSError as exc:
        print("Warning: verified release active; stale release cleanup failed:", exc, file=sys.stderr, flush=True)

def quiet_window():
    for timer in ("tarkovstats-host-night.timer","tarkovstats-host-retention.timer"):
        if run("systemctl","show","--value","-p","ActiveState",timer)!="active": continue
        next_run=run("systemctl","show","--value","-p","NextElapseUSecRealtime",timer)
        if not next_run or next_run in ("n/a","infinity"):raise Deferred("cannot confirm next "+timer)
        seconds=int(run("date","--date",next_run,"+%s"))-time.time()
        if seconds<480:raise Deferred("near scheduled "+timer)

def apply(manual=False):
    if not manual and not (BASE/"pending.json").exists() and not (QUEUE/"incoming").exists(): return
    quiet_window()
    # The host Night acquires a shared flock on this exact pre-existing inode.
    with LOCK.open("r") as lock:
        try: fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError: raise Deferred("Night or another deployment owns the lock")
        if (BASE/"pending.json").exists():
            restore(json.loads((BASE/"pending.json").read_text()))
            return
        if manual:
            tx=json.loads((BASE/"last-success.json").read_text())
            check((BASE/"current").resolve()==BASE/tx["candidate"],"not at the last successful revision")
            state("pending.json",tx);restore(tx);return
        incoming=QUEUE/"incoming"
        if not incoming.exists(): return
        with os.fdopen(os.open(incoming,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK),"rb") as f:
            s=os.fstat(f.fileno())
            check(stat.S_ISREG(s.st_mode) and s.st_nlink==1 and 0<s.st_size<=LIMIT+128,"bad spool file")
            ids=json.loads(f.readline(100))
            check(len(ids)==3 and all(type(i) is int and 0<i<10**16 for i in ids),"bad identifiers")
            key=[s.st_dev,s.st_ino,s.st_mtime_ns,s.st_size]
            record=BASE/"processed.json"
            if record.exists() and json.loads(record.read_text())["key"]==key:return
            try:
                sha,digest,length=validate(ids)
                check(length<=LIMIT,"oversize artifact")
                data=f.read(LIMIT+1)
                check(len(data)==length and hashlib.sha256(data).hexdigest()==digest,"GitHub digest mismatch")
                dest=BASE/sha
                if not dest.exists():
                    check(shutil.disk_usage(BASE).free>1_500_000_000,"insufficient disk headroom")
                    with tempfile.TemporaryDirectory(dir=BASE,prefix=".stage-") as tmp:
                        d=Path(tmp)/"app";d.mkdir(mode=0o755)
                        extract(data,sha,d);os.rename(d,dest);syncdir(BASE)
                # Recheck the branch immediately before restart; never run two promotions concurrently.
                check(metadata("git/ref/heads/main")["object"]["sha"]==sha,"superseded main")
                try: promote(sha)
                except Exception:
                    if not (BASE/"pending.json").exists():state("processed.json",{"key":key,"result":"did not promote","sha":sha})
                    raise
                state("processed.json",{"key":key,"result":"success","sha":sha})
            except Invalid as exc:
                state("processed.json",{"key":key,"result":str(exc)});raise

if __name__=="__main__":
    if sys.argv[1:] not in ([],["--rollback"]):sys.exit("usage: host.py [--rollback]")
    try:apply(sys.argv[1:]==["--rollback"])
    except Deferred as e: print("Deferred:",e)
