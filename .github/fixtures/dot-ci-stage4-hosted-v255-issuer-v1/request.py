"""Offline v255 request model and permit gate. No dispatch or live I/O."""
import re
UNIT="tarkovstatswebtrialcontroller.service"
EXE="/usr/local/libexec/tarkovstats/web-trial-supervisor"
METHOD="StartTransientUnit"
SIGNATURE="ssa(sv)a(sa(sv))"
LEAVES=(UNIT,UNIT+".d",UNIT+".wants",UNIT+".requires",UNIT+".upholds","service.d")
H=re.compile("[a-f0-9]{64}\\Z")
class Hold(ValueError): pass
def need(test):
 if not test:raise Hold("transient_supervisor_not_qualified")
def request(controller_sha):
 need(type(controller_sha)is str and H.fullmatch(controller_sha) and int(controller_sha,16)>0)
 argv=(EXE,)  # no site, window, shell, or positional argument can be injected
 props=(
 ("Description","s","Fixed TarkovStats web trial supervisor"),
 ("Type","s","exec"),("ExecStart","a(sasb)",((EXE,argv,False),)),
 ("User","s","root"),("Slice","s","system.slice"),
 ("DefaultDependencies","b",True),("RemainAfterExit","b",False),
 ("Restart","s","no"),("KillMode","s","control-group"),
 ("StandardInput","s","null"),("StandardOutput","s","null"),("StandardError","s","null"),
 ("TimeoutStartUSec","t",15_000_000),("TimeoutStopUSec","t",12_000_000),
 ("RuntimeMaxUSec","t",900_000_000)
 )
 return (UNIT,"fail",props,())

def gate(req,*,controller_sha,unit_paths,observe):
 """Pre-dispatch only; observe is a separately authenticated source.
 It must read effective UnitPath; prove no-fragment/exact name absence in
 manager by read-only GetUnit (genuine NoSuchUnit), no jobs; check all
 listed leaves through held nofollow directories (only ENOENT is absence);
 prove exact protected executable and separate no-pull/no-trigger authority.
 Refuse any uncertainty. No capability to send the request is returned."""
 need(req==request(controller_sha) and type(unit_paths)is tuple and 0<len(unit_paths)<=32 and
      len(set(unit_paths))==len(unit_paths) and all(type(p)is str and re.fullmatch(r"/(?:[a-zA-Z0-9_.-]+/)*[a-zA-Z0-9_.-]+",p) and
      not {"..","."}&set(p.split("/")) for p in unit_paths))
 expected=dict(name=UNIT, managerNoSuchUnit=True, jobs=(), paths=unit_paths,
     absent=tuple((p,tuple((x,True) for x in LEAVES)) for p in unit_paths),
     exe=(EXE,controller_sha,"0:0",True), fixedDependencies=True)
 def valid():
  q=observe()
  need(type(q)is dict and set(q)==set(expected) and q==expected and
       q["managerNoSuchUnit"] is q["fixedDependencies"] is q["exe"][3] is True and
       all(f is True for _,rows in q["absent"] for _,f in rows))
  return q
 need(valid()==valid())
 return True

def activated(*,sample,job_path,job_id,invocation,manager_pid,controller_sha):
 """Pre-qualification only, after independently authenticated same-job done.
 Default system dependencies are expected, but no additional effective pulls,
 triggers, or inherited extra execution are accepted by the source sampler."""
 need(type(job_id)is int and 0<job_id<2**32 and job_path=="/org/freedesktop/systemd1/job/"+str(job_id) and
      type(manager_pid)is int and manager_pid>1 and type(invocation)is str and re.fullmatch("[a-f0-9]{32}",invocation) and int(invocation,16)>0)
 need(type(sample)is dict and set(sample)==set(("unit","jobPath","jobId","result","invocation","pid","state","sub","dropIns","controller","fixedGraph","effectiveRequest")) and
      sample==dict(unit=UNIT,jobPath=job_path,jobId=job_id,result="done",invocation=invocation,pid=manager_pid,state="active",
                   sub="running",dropIns=(),controller=controller_sha,fixedGraph=True,effectiveRequest=request(controller_sha)) and
      sample["fixedGraph"] is True)
 return True
