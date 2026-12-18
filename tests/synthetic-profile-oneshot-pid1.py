"""Read-only typed receipt for the distinct manual profile-only service."""
import hashlib,json,os,re,stat,subprocess,sys

UNIT='example-synthetic-profile-oneshot.service'
WRAPPER='/run/example-synthetic-profile-once/actor.sh'
BASE=['/usr/bin/busctl','--system','--auto-start=no','--allow-interactive-authorization=no','--timeout=2','--json=short']
DEST='org.freedesktop.systemd1'
PATH='/org/freedesktop/systemd1'
FRAGMENT='/run/systemd/system/'+UNIT
HEX=re.compile('[0-9a-f]{32}\\Z')
class Hold(RuntimeError):pass
def need(x):
 if not x:raise Hold('typed predicate line '+str(sys._getframe(1).f_lineno))
def q(signature,*a):
 p=subprocess.run(BASE+list(a),capture_output=True,timeout=3,check=True)
 need(not p.stderr and len(p.stdout)<=65536)
 o=json.loads(p.stdout)
 need(set(o)=={'type','data'} and o['type']==signature)
 return o['data']
def pid_start(pid,cgroup):
 with open(f'/proc/{pid}/stat',encoding='ascii') as f:s=f.read(4096)
 need(s.startswith(str(pid)+' (') and ') ' in s)
 v=s.rsplit(') ',1)[1].split()
 need(len(v)>=20 and v[0] not in ('Z','X') and v[19].isdigit())
 with open(f'/proc/{pid}/cgroup',encoding='ascii') as f:need(f.read(4096)==(f'0::{cgroup}'+chr(10)))
 return int(v[19])
def row(job):
 ret=q('a(usssoo)','call',DEST,PATH,DEST+'.Manager','ListJobs')
 need(type(ret)is list and len(ret)==1 and type(ret[0])is list)
 rows=ret[0]
 need(all(type(r)is list and len(r)==6 and type(r[0])is int and all(type(s)is str for s in r[1:]) for r in rows))
 target=[r for r in rows if r[1]==UNIT]
 need(len(target)==1 and target[0][2:4]==['start','running'] and target[0][4]==job)
 return target[0]
def effective(u,v):
 need(u('s','FragmentPath')==FRAGMENT and u('as','DropInPaths')==[] and u('b','NeedDaemonReload') is False)
 with os.fdopen(os.open(FRAGMENT,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK),'rb') as f:
  s=os.fstat(f.fileno());need(s.st_uid==0 and s.st_nlink==1 and stat.S_ISREG(s.st_mode) and stat.S_IMODE(s.st_mode)==0o644)
  b=f.read(32769);need(len(b)<=32768)
 e=v('as','Environment')
 need(type(e)is list and all(type(x)is str and '=' in x for x in e) and len({x.split('=',1)[0] for x in e})==len(e))
 return dict(unitSha256=hashlib.sha256(b).hexdigest(),environmentSha256=hashlib.sha256(json.dumps(sorted(e),separators=(',',':')).encode()).hexdigest())
def snapshot(job,prev=None):
 need(re.fullmatch(PATH+'/job/[1-9][0-9]*',job))
 j=row(job); path=j[5]
 need(re.fullmatch(PATH+'/unit/[A-Za-z0-9_]+',path))
 def u(s,k):return q(s,'get-property',DEST,path,DEST+'.Unit',k)
 def v(s,k):return q(s,'get-property',DEST,path,DEST+'.Service',k)
 with open('/proc/sys/kernel/random/boot_id',encoding='ascii') as f:boot=f.read(80).strip()
 need(u('s','Id')==UNIT and u('s','ActiveState')=='activating' and u('s','SubState')=='start' and u('b','NeedDaemonReload') is False)
 invocation=u('ay','InvocationID')
 need(type(invocation)is list and len(invocation)==16 and all(type(x)is int and 0<=x<=255 for x in invocation))
 inv=bytes(invocation).hex()
 need(HEX.fullmatch(inv) and int(inv,16)!=0 and inv!=prev)
 c=v('s','ControlGroup');need(c=='/system.slice/'+UNIT)
 pid=v('u','MainPID');need(type(pid)is int and pid>1)
 cmds=v('a(sasasttttuii)','ExecStartEx')
 need(len(cmds)==1 and len(cmds[0])==10 and cmds[0][:3]==['/bin/sh',['/bin/sh',WRAPPER],[]] and cmds[0][7]==pid)
 need(v('a(sb)','EnvironmentFiles')==[] and v('as','UnsetEnvironment')==[] and v('as','PassEnvironment')==[])
 for k in ('ExecCondition','ExecStartPre','ExecStartPost','ExecStop','ExecStopPost'):
  need(v('a(sasbttttuii)',k)==[])
 need(v('s','Type')=='oneshot' and v('s','Restart')=='no' and v('b','RemainAfterExit') is True)
 start=pid_start(pid,c)
 need(j==row(job) and u('ay','InvocationID')==invocation and v('u','MainPID')==pid and pid_start(pid,c)==start)
 eff=effective(u,v)
 need(j==row(job) and u('ay','InvocationID')==invocation and v('u','MainPID')==pid)
 return dict(boot=boot,invocation=inv,mainPid=pid,pidStart=start,cgroup=c,job=job,**eff)
def terminal(path,invocation,observed_boot):
 # Existing retained oneshot only; do not acquire or start a new incarnation.
 ret=q('a(ssssssouso)','call',DEST,PATH,DEST+'.Manager','ListUnitsByPatterns','asas','0','1',UNIT)
 need(type(ret)is list and len(ret)==1 and type(ret[0])is list)
 rows=[r for r in ret[0] if type(r)is list and len(r)==10 and r[0]==UNIT]
 need(len(rows)==1 and rows[0][6]==path and rows[0][7]==0)
 def u(s,k):return q(s,'get-property',DEST,path,DEST+'.Unit',k)
 def v(s,k):return q(s,'get-property',DEST,path,DEST+'.Service',k)
 with open('/proc/sys/kernel/random/boot_id',encoding='ascii') as f:need(f.read(80).strip()==observed_boot)
 expected=list(bytes.fromhex(invocation));need(len(expected)==16 and any(expected))
 need(u('ay','InvocationID')==expected and u('s','ActiveState')=='active' and u('s','SubState')=='exited')
 need(v('u','MainPID')==0 and v('s','Result')=='success' and v('i','ExecMainCode')==1 and v('i','ExecMainStatus')==0)
 need(u('ay','InvocationID')==expected)
 return True


def vacancy():
 ret=q('a(ssssssouso)','call',DEST,PATH,DEST+'.Manager','ListUnitsByPatterns','asas','0','1',UNIT)
 need(ret==[[]])
 jobs=q('a(usssoo)','call',DEST,PATH,DEST+'.Manager','ListJobs')
 need(type(jobs)is list and len(jobs)==1 and type(jobs[0])is list and all(type(r)is list and len(r)==6 for r in jobs[0]))
 need(not any(r[1]==UNIT for r in jobs[0]))
 paths=q('as','get-property',DEST,PATH,DEST+'.Manager','UnitPath')
 need(type(paths)is list and len(paths)>=3 and '/run/systemd/system' in paths and all(type(x)is str and os.path.isabs(x) for x in paths))
 for directory in paths:
  try:
   with os.scandir(directory) as entries:
    for ent in entries:
     need(ent.name not in (UNIT,UNIT+'.d',UNIT+'.wants',UNIT+'.requires',UNIT+'.upholds'))
     if ent.name.endswith(('.wants','.requires','.upholds')):
      need(not os.path.lexists(os.path.join(directory,ent.name,UNIT)))
  except FileNotFoundError:pass

if __name__=='__main__':
 import sys,time
 root='/run/example-synthetic-profile-once'
 unit_text="""[Unit]
Description=Synthetic test, writes only fixtures in /run

[Service]
Type=oneshot
RemainAfterExit=yes
Restart=no
Slice=system.slice
ExecStart=/bin/sh /run/example-synthetic-profile-once/actor.sh
Environment=FIXTURE_MODE=proof
TimeoutStartSec=30s
TimeoutStopSec=3s
KillMode=control-group
"""
 actor="""#!/bin/sh
set -eu
d=/run/example-synthetic-profile-once
: > "$d/actor-entered"
[ "${FIXTURE_MODE:-}" = proof ]
printf '%s\\n' "${INVOCATION_ID:?}" > "$d/invocation"
n=0
while [ ! -f "$d/allow" ]; do
 [ "$n" -lt 100 ] || exit 74
 sleep 0.2
 n=$((n+1))
done
"""
 made_dir=False;made_unit=False;did_dispatch=False
 def create(at,data,mode):
  fd=os.open(at,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,mode)
  with os.fdopen(fd,'w') as f:
   f.write(data)
 def run(*cmd):
  subprocess.run(cmd,check=True,timeout=10,stdin=subprocess.DEVNULL)
 try:
  need(os.geteuid()==0 and os.path.realpath('/proc/1/exe').endswith('/systemd'))
  need(os.environ.get('GITHUB_ACTIONS')=='true' and os.environ.get('RUNNER_ENVIRONMENT')=='github-hosted')
  need(re.fullmatch(r'[1-9][0-9]{0,20}',os.environ.get('GITHUB_RUN_ID','')) and re.fullmatch(r'[1-9][0-9]{0,8}',os.environ.get('GITHUB_RUN_ATTEMPT','')))
  executable=os.path.realpath('/bin/sh')
  need(executable in ('/usr/bin/dash','/bin/dash','/usr/bin/bash','/bin/bash'))
  shell_stat=os.stat(executable,follow_symlinks=False)
  need(stat.S_ISREG(shell_stat.st_mode) and shell_stat.st_uid==0 and not shell_stat.st_mode&0o022 and bool(shell_stat.st_mode&0o100))
  vacancy()
  os.mkdir(root,0o700);made_dir=True
  create(root+'/actor.sh',actor,0o755)
  create(FRAGMENT,unit_text,0o644);made_unit=True
  run('/usr/bin/systemctl','daemon-reload')
  did_dispatch=True
  raw=q('o','call',DEST,PATH,DEST+'.Manager','StartUnit','ss',UNIT,'fail')
  need(type(raw)is list and len(raw)==1)
  job=raw[0];end=time.monotonic()+10
  got=None; first_failure=None; last_failure=None
  while time.monotonic()<end:
   try:
    with open(root+'/invocation',encoding='ascii') as i: inv=i.read(80).strip()
    sample=snapshot(job)
    need(sample['invocation']==inv)
    got=sample
    break
   except (OSError,Hold,subprocess.SubprocessError) as err:
    if isinstance(err,Hold):why=str(err)
    elif isinstance(err,subprocess.CalledProcessError):why='busctl '+str(err.cmd[-1])+':'+str(err.returncode)
    else:why=type(err).__name__
    if first_failure is None:first_failure=why
    last_failure=why
    time.sleep(.10)
  if got is None:
   exact=q('o','call',DEST,PATH,DEST+'.Manager','GetUnit','s',UNIT)
   need(type(exact)is list and len(exact)==1 and re.fullmatch(PATH+'/unit/[A-Za-z0-9_]+',exact[0]))
   def prop(s,k):return q(s,'get-property',DEST,exact[0],DEST+'.Service',k)
   result=prop('s','Result'); code=prop('i','ExecMainCode'); status=prop('i','ExecMainStatus')
   need(re.fullmatch('[a-z-]{1,35}',result) and type(code)is int and type(status)is int)
   raise Hold('no typed snapshot: first='+str(first_failure)+' last='+str(last_failure)+
              ' actorEntered='+str(os.path.isfile(root+'/actor-entered'))+
              ' manager='+str((result,code,status)))
  need(got['unitSha256']==hashlib.sha256(unit_text.encode()).hexdigest())
  want=hashlib.sha256(json.dumps(['FIXTURE_MODE=proof'],separators=(',',':')).encode()).hexdigest()
  need(got['environmentSha256']==want)
  try:snapshot(job,got['invocation'])
  except Hold:pass
  else:raise Hold('stale invocation admitted')
  path=row(job)[5]
  create(root+'/allow','approved\\n',0o600)
  end=time.monotonic()+10;done=False
  while time.monotonic()<end:
   try:
    if terminal(path,got['invocation'],got['boot']):done=True;break
   except (Hold,subprocess.SubprocessError) as err:
    last_failure=str(err) if isinstance(err,Hold) else type(err).__name__
    time.sleep(.10)
  if not done:raise Hold('no terminal: '+str(last_failure))
  try:terminal(path,'f'*32,got['boot'])
  except Hold:pass
  else:raise Hold('stale terminal accepted')
 finally:
  errors=[]
  def clean(fn):
   try:fn()
   except (OSError,subprocess.SubprocessError,Hold,ValueError) as e:errors.append(type(e).__name__)
  if did_dispatch:
   clean(lambda:run('/usr/bin/systemctl','stop',UNIT))
   def no_job():
    ret=q('a(usssoo)','call',DEST,PATH,DEST+'.Manager','ListJobs')
    need(type(ret)is list and len(ret)==1 and type(ret[0])is list and all(type(r)is list and len(r)==6 for r in ret[0]))
    need(not any(r[1]==UNIT for r in ret[0]))
   clean(no_job)
  if made_unit:
   clean(lambda:os.unlink(FRAGMENT))
   clean(lambda:run('/usr/bin/systemctl','daemon-reload'))
  if made_dir:
   for leaf in ('allow','invocation','actor-entered','actor.sh'):
    def drop():
     try:os.unlink(root+'/'+leaf)
     except FileNotFoundError:pass
    clean(drop)
   clean(lambda:os.rmdir(root))
  if errors:raise Hold('synthetic cleanup failed: '+','.join(errors))
  need(not os.path.lexists(FRAGMENT) and not os.path.lexists(root))

 print('TYPED_REAL_PID1_FIXTURE_OK')
