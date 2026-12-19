"""Synthetic hosted v255 scope only. No imports from or paths to the real
project runtime; only test receipt and two freshly named transient units.
Never runs Docker, network services, scanner, real data or production SSH."""
import ctypes
import hashlib
import json
import os
import re
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path

ROOT=Path("/run/tarkovstats-web-supervisor-ci-v1")
EXE=Path("/usr/local/libexec/tarkovstats/web-trial-supervisor")
ISSUER="tarkovstatswebtrialissuerci.service"
MEMBER=ROOT/"lab.py"
H=10**9
CASE=("before","rename","after")
KNOWN={
 "request":("request.py","3768ffa55c6415dedf472c09bf64cc59c7f7e3249a99a5d93b15b00cc1509783"),
 "wire":("wire.py","5b63fd6cc844f684f635d6d47ad1ae7c08b0cb17d555a2b599a160146648bfba"),
 "metadata":("metadata.py","41debe8176e51f3d8d5e36c42a93601a73ebeff90f69990b7a7c63c6cd49b8d1"),
 "pre":("preadmission.py","479ce5a9f9497497e5b957f648da0bf0e0d5c046a35b27c3cd5d8857db6e665f"),
 "handshake":("activation.py","433d068ac01f6306bb426d2cdd44912494bbe816ad715dd6505d39e5fd57bb1f"),
 "bus":("bus.py","e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23"),
 "exec":("exec.py","799102eaf903cb778570fe39a5f30f8965d66e49ca437b14394723182f88f153"),
 "issuer":("issuer.py","d9ebc2ae7c6a0f85e856d64921cf2f9bb3f1ddb5b8a6f20f9bbf68fb07311697")
}
SAFE_ENV={"PATH":"/usr/bin:/bin","LANG":"C","LC_ALL":"C","SYSTEMD_COLORS":"0","SYSTEMD_PAGER":"cat"}
D=os.O_RDONLY|os.O_NOFOLLOW|os.O_DIRECTORY|os.O_CLOEXEC
F=os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC
def need(test,tag):
 if not test:raise ValueError(tag)
def sha(v):return hashlib.sha256(v).hexdigest()
def canon(q):return (json.dumps(q,ensure_ascii=True,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()
def call(tokens,seconds,cap=8192):
 p=subprocess.run(tokens,env=SAFE_ENV,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=seconds)
 need(len(p.stdout)<=cap and len(p.stderr)<=cap,"bounded_synthetic_command")
 return p.returncode,p.stdout
def load(raw,tag):
 x={"__name__":"fixed_supervisor_lab_"+tag};exec(compile(raw,tag,"exec"),x);return x
def fdroot():
 fd=os.open(ROOT,D)
 z=os.fstat(fd)
 need(z.st_uid==z.st_gid==0 and stat.S_IMODE(z.st_mode)==0o700,"fixture_root_shape")
 return fd
def anchor(fd,x):
 z=os.fstat(fd);p=os.stat(ROOT,follow_symlinks=False)
 return stat.S_ISDIR(z.st_mode) and z.st_uid==z.st_gid==0 and stat.S_IMODE(z.st_mode)==0o700 and (z.st_dev,z.st_ino)==(p.st_dev,p.st_ino)==x
def read(fd,name,mode=0o400,cap=60000):
 f=os.open(name,F,dir_fd=fd)
 try:
  z=os.fstat(f)
  need(stat.S_ISREG(z.st_mode) and z.st_uid==z.st_gid==0 and z.st_nlink==1 and stat.S_IMODE(z.st_mode)==mode and 0<z.st_size<=cap,"protected_fixture_leaf")
  with os.fdopen(f,"rb",closefd=False) as ff:b=ff.read(cap+1)
  y=os.stat(name,dir_fd=fd,follow_symlinks=False)
  need(len(b)==y.st_size==z.st_size and (z.st_dev,z.st_ino,z.st_ctime_ns)==(y.st_dev,y.st_ino,y.st_ctime_ns),"fixture_leaf_not_replaced")
  return b
 finally:os.close(f)
def put(fd,name,q,mode=0o400):
 f=os.open(name,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW|os.O_CLOEXEC,mode,dir_fd=fd)
 with os.fdopen(f,"wb") as w:
  os.fchmod(w.fileno(),mode);w.write(q);w.flush();os.fsync(w.fileno())
 os.fsync(fd)
def atomic_result(fd,name,obj):
 need(name in ("worker-result.json","worker-take-complete.json"),"only_fixture_observation_markers")
 tmp="."+name+".pending"
 put(fd,tmp,canon(obj))
 # O_EXCL pending is private; final readers see only all canonical bytes.
 l=ctypes.CDLL(None,use_errno=True)
 a=l.renameat2
 a.argtypes=(ctypes.c_int,ctypes.c_char_p,ctypes.c_int,ctypes.c_char_p,ctypes.c_uint);a.restype=ctypes.c_int
 need(a(fd,tmp.encode("ascii"),fd,name.encode("ascii"),1)==0,"fixture_result_already_or_ambiguously_published")
 os.fsync(fd)
def datum(fd,n):
 b=read(fd,n,0o400,4096);q=json.loads(b);need(type(q)is dict and canon(q)==b,"fixture_object_shape");return q
def sources(fd):
 x={k:read(fd,name) for k,(name,_) in KNOWN.items()}
 need({k:sha(z) for k,z in x.items()}=={k:spec[1] for k,spec in KNOWN.items()},"synthetic_pinned_input_bundle")
 return x
def fixture_error(where,e):
 if where not in ("issuer","worker","driver"):return
 detail=str(e)
 safe={"typed_effective_transient_supervisor_not_verified","fixed_supervisor_preadmission_not_proven",
       "transient_supervisor_not_qualified","could_not_marshal_fixed_supervisor",
       "typed manager result/refused","matching_job_removed_done_required_no_replay",
       "same_reserved_current_scope_before_single_enqueue","no_activation_drift",
       "supervisor_consume_ambiguous_never_repeat","fixture_receiver_did_not_consume"}
 label=detail if detail in safe else "other"
 try:
  fd=fdroot()
  try:put(fd,where+"-hold.json",canon(dict(where=where,tag=label)))
  finally:os.close(fd)
 except (ValueError,OSError):pass
def here():
 raw=Path("/etc/os-release").read_text("ascii")
 need(os.geteuid()==os.getegid()==0 and Path("/proc/1/comm").read_text("ascii")=="systemd\n" and
      Path("/run/dbus/system_bus_socket").is_socket() and Path("/sys/fs/cgroup/cgroup.controllers").is_file() and
      '\nVERSION_ID="24.04"\n' in '\n'+raw and not Path("/var/lib/tarkovstats-private-stage").exists(),"not_a_disposable_noble_fixture")
 rc,x=call(("/usr/bin/systemd","--version"),2)
 need(rc==0 and x.splitlines()[0].startswith(b"systemd 255 "),"fixture_systemd_255_required")
 boot=Path("/proc/sys/kernel/random/boot_id").read_text("ascii").strip()
 need(re.fullmatch("[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}",boot),"actual_fixture_boot")
 return boot
def plan(fd):
 x=datum(fd,"config.json")
 need(set(x)=={"mode","warden","nonce","permit","case"} and x["mode"]=="synthetic-v255-hosted-lab/v1" and
      x["case"] in CASE and re.fullmatch("[a-f0-9]{64}",x["warden"]) and re.fullmatch("[a-f0-9]{32}",x["nonce"]) and
      x["permit"]["boot"]==here(),"strict_synthetic_plan")
 return x
def live_issuer(fd,meta):
 v=datum(fd,"issuer-actor.json")
 need(set(v)=={"scope","pid","birth","case"} and v["scope"]=="fixture-only-independent-issuer" and
      type(v["pid"])is type(v["birth"])is int and v["pid"]>1 and v["birth"]>0 and v["case"]==meta["case"],"typed_fixture_issuer_identity")
 return v
def issuer():
 fd=fdroot()
 try:
  x=sources(fd);cfg=plan(fd);g=load(x.pop("issuer"),"issuer")
  exact=g["load"];pid=os.getpid()
  need(g["proc"](pid,"cgroup")==("0::/system.slice/"+ISSUER+"\n").encode(),"must_be_separate_fixture_issuer_cgroup")
  put(fd,"issuer-actor.json",canon(dict(scope="fixture-only-independent-issuer",pid=pid,birth=g["birth"](pid),case=cfg["case"])))
  def die(tag):
   put(fd,"issuer-fault.json",canon(dict(case=cfg["case"],boundary=tag)))
   os.kill(pid,signal.SIGKILL)
   raise AssertionError("fixture signal not delivered")
  def l(raw,k):
   m=exact(raw,k)
   if k!="handshake":return m
   a=m["activate"]
   def invoke(*args,**kwargs):
    if cfg["case"]=="before":
     # This hook is reached only after the actual typed same-job done, active
     # actor and retained effective properties from the real issuer.
     die("after_real_done_before_publication")
    if cfg["case"]=="rename":
     fs=os.fsync
     # The fault receipt put has its own directory sync; avoid recursion by
     # leaving no subsequent fsync hooked as the issuer itself terminates.
     def once(target):
      if target==fd and (ROOT/"activation.json").is_file():
       os.fsync=fs;os.kill(pid,signal.SIGKILL)
       raise AssertionError("fixture signal not delivered")
      return fs(target)
     put(fd,"issuer-fault.json",canon(dict(case=cfg["case"],boundary="publisher_fault_armed")))
     os.fsync=once
     try:return a(*args,**kwargs)
     finally:os.fsync=fs
    out=a(*args,**kwargs)
    end=time.monotonic_ns()+5*H
    while time.monotonic_ns()<end:
     try:ack=datum(fd,"worker-take-complete.json")
     except FileNotFoundError:pass
     else:
      used=datum(fd,"consumed.json")
      need(ack==dict(scope="fixture_take_returned_and_fsynced",receipt=sha(canon(used))),"receiver_commit_marker_mismatch")
      die("after_receiver_committed_consumption")
     time.sleep(.025)
    raise ValueError("fixture_receiver_did_not_consume")
   m["activate"]=invoke
   return m
  g["load"]=l
  m=load(x["request"],"model")
  same=lambda p:p==cfg["permit"] and p["boot"]==cfg["permit"]["boot"]
  g["one"](x,fd,cfg["permit"],boot=cfg["permit"]["boot"],nonce=cfg["nonce"],controller=cfg["warden"],
       authorize=same,check=anchor,approved=lambda p,q:same(p) and q==m["request"](cfg["warden"]))
  raise ValueError("synthetic_fixture_expected_issuer_signal")
 finally:os.close(fd)
def worker():
 fd=fdroot();bus=None;ref=False
 try:
  cfg=plan(fd);x=sources(fd)
  h=load(x["handshake"],"accept");v=load(x["metadata"],"status");prechk=load(x["pre"],"preadmission")
  i=load(x["issuer"],"kernel")
  m=load(x["request"],"model")
  pid=os.getpid();p=i["birth"](pid);inv=os.environ.get("INVOCATION_ID")
  need(type(inv)is str and re.fullmatch("[a-f0-9]{32}",inv) and int(inv,16)>0 and
       i["proc"](pid,"cgroup")==("0::/system.slice/"+m["UNIT"]+"\n").encode(),"real_worker_in_own_systemd_cgroup")
  # The worker may start before its issuer observes JobRemoved. Do not await
  # anything privileged except ordinary read-only metadata, and do not enter
  # accepted() until the local protected activation is actually delivered.
  bus=load(x["bus"],"bus")["Bus"]()
  bus.method(b"RefUnit",m["UNIT"].encode());ref=True
  need(bus.method(b"GetUnit",m["UNIT"].encode(),returns=b"o")==v["OBJ"],"worker_retains_exact_live_object")
  same=lambda p:p==cfg["permit"]
  q=h["attempt"](fd,cfg["permit"],cfg["permit"]["boot"],cfg["warden"],time.monotonic_ns,same,anchor)
  def observe():
   main=v["observable"](bus,x["request"],x["exec"],cfg["warden"],birth=i["birth"],actual_cgroup=lambda z:i["proc"](z,"cgroup"),
      dependency_active=lambda target:prechk["active"](bus,target),queue_empty=lambda:prechk["no_jobs"](bus),
      requested_us=q["created"]//1000,observed_us=min(time.monotonic_ns(),q["until"])//1000)
   return dict(unit=m["UNIT"],active="active",sub="running",invocation=main["invocation"],pid=main["pid"],birth=main["birth"],
             cgroup="/system.slice/"+m["UNIT"],noJob=prechk["no_jobs"](bus),effectiveGraph=main["effectiveGraph"],controller=cfg["warden"])
  while time.monotonic_ns()<q["until"]:
   try:token=h["take"](fd,cfg["permit"],boot=cfg["permit"]["boot"],controller=cfg["warden"],req_source=x["request"],
     own=lambda:(pid,i["birth"](pid),inv),observe=observe,clock=time.monotonic_ns,authorize=same,check=anchor)
   except h["Hold"]:
    if time.monotonic_ns()>=q["until"] and not (ROOT/"activation.json").exists():continue
    raise
   if token is not None:break
   time.sleep(.025)
  else:
   if not (ROOT/"activation.json").exists() and not (ROOT/"consumed.json").exists():
    atomic_result(fd,"worker-result.json",dict(case=cfg["case"],status="inert_without_activation",siteTouched=False))
    return
   raise ValueError("fixture_actor_eligibility_expired_with_partial_receipt")
  atomic_result(fd,"worker-take-complete.json",dict(scope="fixture_take_returned_and_fsynced",receipt=token["consumed"]))
  hs=live_issuer(fd,cfg)
  end=time.monotonic_ns()+6*H
  while time.monotonic_ns()<end:
   try:still=i["birth"](hs["pid"])==hs["birth"]
   except FileNotFoundError:still=False
   if still is False:
    atomic_result(fd,"worker-result.json",dict(case=cfg["case"],status="one_synthetic_sentinel_after_issuer_death",siteTouched=False))
    return
   time.sleep(.025)
  raise ValueError("fixture_issuer_death_not_distinct")
 finally:
  try:
   if ref:bus.method(b"UnrefUnit",m["UNIT"].encode())
  finally:
   if bus is not None:bus.close()
   os.close(fd)
def observe_result(case):
 fd=fdroot()
 try:
  cfg=plan(fd)
  need(cfg["case"]==case,"same_fixture_fault_case")
  end=time.monotonic_ns()+25*H
  while time.monotonic_ns()<end:
   try:d=datum(fd,"worker-result.json")
   except FileNotFoundError:time.sleep(.10)
   else:break
  else:
   for label in ("issuer","worker"):
    try:h0=datum(fd,label+"-hold.json")
    except FileNotFoundError:continue
    report=h0.get("tag")
    if type(report)is str and re.fullmatch("[a-z_ /]{1,60}",report):
     print("STAGE4_V255_PHASE_HOLD "+label+" "+report,flush=True)
   raise ValueError("failed_to_observe_exact_fixture_worker_result")
  rc,resp=call(("/usr/bin/systemctl","--system","--no-ask-password","show","--property=ExecMainCode,ExecMainStatus",
      "--value",ISSUER),4,256)
  need(rc==0 and sorted(resp.splitlines())==[b"2",b"9"],"actual_disposable_issuer_was_not_sigkilled")
  if case=="before":
   need(d==dict(case=case,status="inert_without_activation",siteTouched=False) and not (ROOT/"activation.json").exists() and
        not (ROOT/"consumed.json").exists() and not (ROOT/"worker-take-complete.json").exists() and datum(fd,"issuer-fault.json")["boundary"]=="after_real_done_before_publication",
        "no_liveness_before_exact_admitted_local_worker")
  else:
   need(d==dict(case=case,status="one_synthetic_sentinel_after_issuer_death",siteTouched=False) and
        datum(fd,"consumed.json")["scope"]=="fixed_local_supervisor_consumed_v1" and
        datum(fd,"worker-take-complete.json")==dict(scope="fixture_take_returned_and_fsynced",receipt=sha(canon(datum(fd,"consumed.json")))) and
        datum(fd,"issuer-fault.json")["boundary"]==("publisher_fault_armed" if case=="rename" else "after_receiver_committed_consumption"),
        "only_one_confirmed_worker_survived_issuer_death")
  print("STAGE4_REAL_V255_SYNTHETIC_ISSUER_HANDOFF "+case+" "+d["status"],flush=True)
 finally:os.close(fd)
def prepare_and_issue(case,fixture):
 boot=here()
 need(case in CASE and Path(fixture).is_absolute() and os.environ.get("REVIEWED_GITHUB_LANE")=="one-disposable-hosted-v255-lab/v1" and
      os.environ.get("RUNNER_ENVIRONMENT")=="github-hosted" and os.environ.get("GITHUB_REPOSITORY")=="Namsr/tarkov-stats" and
      os.environ.get("GITHUB_EVENT_NAME")=="pull_request" and os.environ.get("GITHUB_RUN_ATTEMPT")=="1",
      "fixture_only_explicit_reviewed_hosted_lane_required")
 # All package/test inputs are hashed by bytes before copying to any root
 # path. No execution from checkout, no local state carried into this VM.
 source={}
 for name,h0 in KNOWN.values():
  p=Path(fixture)/name
  fd=os.open(p,F)
  try:
   q=os.fstat(fd);need(stat.S_ISREG(q.st_mode) and q.st_nlink==1 and 0<q.st_size<=131072,"fixture_source_leaf")
   with os.fdopen(fd,"rb",closefd=False) as t:b=t.read(131073)
   need(len(b)==q.st_size and sha(b)==h0,"fixture_exact_source")
   source[name]=b
  finally:os.close(fd)
 b=globals().get("VERIFIED_HOSTED_LAB_BYTES")
 need(type(b)is bytes and 0<len(b)<=32768 and sha(b)==os.environ.get("LAB_PY_SHA256"),
      "entry_was_not_the_reviewed_exact_lab_body")
 # Every effect below is fixture-private. A marker from a prior attempt is a
 # hard stop; do not clean up or retry a mismatched directory.
 need(not ROOT.exists() and not ROOT.is_symlink() and not EXE.exists() and not EXE.is_symlink() and
      not EXE.parent.exists() and not EXE.parent.is_symlink(),"fresh_disposable_fixture_only")
 os.mkdir(ROOT,0o700);fd=fdroot()
 try:
  for name,raw in source.items():put(fd,name,raw)
  put(fd,"lab.py",b)
  ld=EXE.parent.parent
  if not ld.exists():ld.mkdir(mode=0o755)
  top=os.open(ld,D)
  try:
   z=os.fstat(top);need(z.st_uid==z.st_gid==0 and not stat.S_IMODE(z.st_mode)&0o022,"safe_disposable_exec_parent")
   os.mkdir(EXE.parent.name,0o700,dir_fd=top);os.fsync(top)
   e=os.open(EXE.parent.name,D,dir_fd=top)
   try:
    stub=f"""#!/usr/bin/python3 -IB
import hashlib,os,stat
d=os.open({str(ROOT)!r},os.O_RDONLY|os.O_NOFOLLOW|os.O_DIRECTORY|os.O_CLOEXEC)
try:
 s=os.fstat(d)
 if s.st_uid or s.st_gid or stat.S_IMODE(s.st_mode)!=0o700:raise SystemExit(75)
 f=os.open('lab.py',os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC,dir_fd=d)
 with os.fdopen(f,'rb') as t:
  s=os.fstat(t.fileno())
  q=t.read(32769)
  if not stat.S_ISREG(s.st_mode) or s.st_uid or s.st_gid or s.st_nlink!=1 or stat.S_IMODE(s.st_mode)!=0o400 or not 0<len(q)==s.st_size<=32768:raise SystemExit(75)
 if hashlib.sha256(q).hexdigest()!={sha(b)!r}:raise SystemExit(75)
 n={{'__name__':'fixed_real_pid1_supervisor_ci'}}
 exec(compile(q,'synthetic_supervisor_fixture','exec'),n)
 try:n['main'](['worker'])
 except Exception as x:
  n['fixture_error']('worker',x)
  raise SystemExit(75) from None
finally:os.close(d)
""".encode("ascii")
    put(e,EXE.name,stub,0o500)
   finally:os.close(e)
  finally:os.close(top)
  now=time.monotonic_ns();nonce=os.getrandom(16).hex()
  pl=dict(scope="one-web-memory-test-always-return/v1",returnMode="always-original",boot=boot,
     window=sha(canon([boot,nonce,"fixture-window"])),plan=sha(canon([case,"fixture-plan"])),
     review=sha(canon([case,sha(b),"fixture-only-review"])),notBefore=now-1_000_000,notAfter=now+120*H)
  put(fd,"config.json",canon(dict(mode="synthetic-v255-hosted-lab/v1",case=case,warden=sha(stub),nonce=nonce,permit=pl)))
 finally:os.close(fd)
 cmd=("/usr/bin/systemd-run","--system","--no-ask-password","--quiet","--wait","--unit="+ISSUER,"--service-type=exec",
      "--property=RuntimeMaxSec=40s","--property=Restart=no","--property=KillMode=control-group",
      "--property=TimeoutStopSec=3s","--","/usr/bin/python3","-IB",str(MEMBER),"issuer")
 rc,out=call(cmd,45)
 need(rc!=0,"fixture_issuer_not_terminated_as_expected")
 # The tester never calls any site, Docker, project manager unit or timer.
 observe_result(case)
def main(argv):
 if len(argv)==3 and argv[0]=="prepare" and argv[1] in CASE:return prepare_and_issue(argv[1],argv[2])
 if argv==["issuer"]:return issuer()
 if argv==["worker"]:return worker()
 if len(argv)==2 and argv[0]=="observe" and argv[1] in CASE:return observe_result(argv[1])
 raise ValueError("fixture_entrypoint_refused")
if __name__=="__main__":
 try:main(sys.argv[1:])
 except Exception as e:
  if sys.argv[1:]==["issuer"]:fixture_error("issuer",e)
  allowed={"typed_effective_transient_supervisor_not_verified","fixed_supervisor_preadmission_not_proven","failed_to_observe_exact_fixture_worker_result"}
  print("STAGE4_V255_FIXTURE_HOLD "+(str(e) if str(e) in allowed else "other"),flush=True)
  raise SystemExit(75) from None
