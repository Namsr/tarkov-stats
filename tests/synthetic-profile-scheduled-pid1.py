"""CI-only, isolated GitHub-hosted PID1, no host data or network."""
import json,os,re,stat,subprocess,sys,time
P='example-isolated-scheduled-parent.service'
C='example-isolated-scheduled-child.service'
D='/run/example-isolated-scheduled'
STATE='/run/example-isolated-scheduled-state'
U='/run/systemd/system/'
API='org.freedesktop.systemd1'
ROOT='/org/freedesktop/systemd1'
BUS=['/usr/bin/busctl','--system','--auto-start=no','--allow-interactive-authorization=no','--timeout=2','--json=short','--']
ENV={'PATH':'/usr/sbin:/usr/bin:/sbin:/bin','LANG':'C','LC_ALL':'C'}
class Hold(RuntimeError):pass
def need(x):
 if not x:raise Hold('fixture predicate '+str(sys._getframe(1).f_lineno))
def run(args,timeout=4):
 r=subprocess.run(args,env=ENV,capture_output=True,timeout=timeout)
 need(r.returncode==0 and len(r.stdout)<=65536)
 return r.stdout
def bus(sig,*a):
 j=json.loads(run(BUS+list(a)))
 need(j.get('type')==sig)
 return j['data']
def prop(p,i,k,t):return bus(t,'get-property',API,p,API+'.'+i,k)
def liveunits(names):
 a=bus('a(ssssssouso)','call',API,ROOT,API+'.Manager','ListUnitsByPatterns','asas','0',str(len(names)),*names)
 need(type(a)is list and len(a)==1 and type(a[0])is list and all(type(r)is list and len(r)==10 and r[0] in names for r in a[0]))
 j={r[0]:r for r in a[0]};need(len(j)==len(a[0]))
 return j
def pid(p):
 need(type(p)is int and p>1)
 with open('/proc/%s/stat'%p,encoding='ascii') as f:a=f.read(4096).rsplit(') ',1)[1].split()
 with open('/proc/%s/cgroup'%p,encoding='ascii') as f:c=f.read(4096)
 need(len(a)>=20 and a[0] not in ('X','Z') and c.startswith('0::') and c.count('\n')==1)
 return int(a[19]),c[3:-1],int(a[1])
def child_caller(actor_pid,group,lookup=pid,parent=os.getppid):
 n=parent();seen=set()
 for _ in range(3):
  if n in seen:return False
  seen.add(n)
  start,c,ppid=lookup(n)
  if start<=0 or c!=group:return False
  if n==actor_pid:return True
  if not (type(ppid)is int and ppid>1):return False
  n=ppid
 return False
def actor(n,r,argv):
 need(r[2:5]==['loaded','activating','start'] and r[6].startswith(ROOT+'/unit/') and r[7]>0 and r[8]=='start')
 p=r[6];v=prop(p,'Unit','InvocationID','ay');x=prop(p,'Service','ExecStartEx','a(sasasttttuii)')
 need(type(v)is list and len(v)==16 and any(v))
 q=prop(p,'Service','MainPID','u');start,cg,_=pid(q)
 need(cg==prop(p,'Service','ControlGroup','s') and cg=='/system.slice/'+n and x[0][:3]==[argv[0],argv,[]] and x[0][7]==q)
 jobs=bus('a(usssoo)','call',API,ROOT,API+'.Manager','ListJobs')
 need([r[7],n,'start','running',r[9],p] in jobs[0])
 return [bytes(v).hex(),q,start,cg]
def take(name,data,mode=0o400):
 f=os.open(name,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,mode)
 with os.fdopen(f,'w') as out:out.write(data);out.flush();os.fsync(out.fileno())
def read(name):
 with open(name,encoding='ascii') as f:return json.load(f)
def boot():
 with open('/proc/sys/kernel/random/boot_id',encoding='ascii') as f:return f.read(80).strip()
def helper(which):
 if which=='publish':
  par=actor(P,liveunits((P,))[P],['/bin/sh',D+'/parent.sh'])
  need(par[1]==os.getppid() and par[0]==os.environ['INVOCATION_ID'])
  take(STATE+'/request',json.dumps([boot(),par]))
 elif which=='consume':
  rr=liveunits((P,C));par=actor(P,rr[P],['/bin/sh',D+'/parent.sh']);ch=actor(C,rr[C],['/bin/sh',D+'/child.sh'])
  need(os.getppid()!=ch[1] and child_caller(ch[1],ch[3]) and ch[0]==os.environ['INVOCATION_ID'] and read(STATE+'/request')==[boot(),par])
  take(STATE+'/claim',json.dumps([boot(),par,ch]))
  print(ch[0])
 else:raise Hold('wrong mode')
def idle(name):
 x=liveunits((name,)).get(name)
 return x is None or x[3] in ('inactive','failed') and x[7]==0
def wait(check,t=10):
 end=time.monotonic()+t
 while time.monotonic()<end:
  try:
   out=check()
   if out:return out
  except (FileNotFoundError,Hold,subprocess.SubprocessError,KeyError,ProcessLookupError):pass
  time.sleep(.08)
 raise Hold('bounded observation expired')
def isolated():
 need(os.geteuid()==0 and os.path.realpath('/proc/1/exe').endswith('/systemd'))
 need(os.environ.get('GITHUB_ACTIONS')=='true' and os.environ.get('RUNNER_ENVIRONMENT')=='github-hosted')
 need(re.fullmatch('[1-9][0-9]{0,20}',os.environ.get('GITHUB_RUN_ID','')))
 paths=prop(ROOT,'Manager','UnitPath','as')
 need(U[:-1] in paths and liveunits((P,C))=={} and not any(r[1] in (P,C) for r in bus('a(usssoo)','call',API,ROOT,API+'.Manager','ListJobs')[0]))
 for root in paths:
  try:
   for n in os.listdir(root):
    need(n not in (P,C,P+'.d',C+'.d') and (not n.endswith(('.wants','.requires','.upholds')) or
         all(not os.path.lexists(os.path.join(root,n,x)) for x in (P,C))))
  except FileNotFoundError:pass
 need(not os.path.lexists(D) and not os.path.lexists(STATE))
 os.mkdir(D,0o700)
 made=[];loaded=False
 svc='[Service]\nType=oneshot\nRestart=no\nTimeoutStartSec=30\nTimeoutStopSec=3\nSlice=system.slice\n'
 try:
  take(D+'/probe.py',open(__file__,encoding='utf-8').read())
  take(D+'/parent.sh',f'''set -eu
[ -f {D}/site-ready ] || exit 75
/usr/bin/python3 -I -B {D}/probe.py publish
/usr/bin/systemctl start {C}
''')
  take(D+'/child.sh',f'''set -eu
token=$(/usr/bin/python3 -I -B {D}/probe.py consume || exit $?; :)
[ -n "$token" ]
printf '%s\\n' "$token" > {D}/child-observed
while [ ! -f {D}/finish ]; do sleep .1; done
''')
  for n,content in ((P,svc+f'ExecStart=/bin/sh {D}/parent.sh\nRuntimeDirectory=example-isolated-scheduled-state\nRuntimeDirectoryMode=0700\nRuntimeDirectoryPreserve=yes\n'),(C,svc+f'ExecStart=/bin/sh {D}/child.sh\nRemainAfterExit=yes\n')):
   take(U+n,content,0o644);made.append(n)
  run(['/usr/bin/systemctl','daemon-reload'],8);loaded=True
  need(not liveunits((C,))) # No lazy load, before independent explicit parent start.
  bus('o','call',API,ROOT,API+'.Manager','StartUnit','ss',P,'fail')
  def deferred():
   r=liveunits((P,)).get(P)
   return r is not None and r[3]=='failed' and r[7]==0 and prop(r[6],'Service','ExecMainStatus','i')==75
  wait(deferred)
  need(liveunits((C,))=={} and not os.path.lexists(STATE+'/request') and not os.path.lexists(STATE+'/claim'))
  take(D+'/site-ready','fixture only')
  bus('o','call',API,ROOT,API+'.Manager','StartUnit','ss',P,'fail')
  wait(lambda:os.path.isfile(D+'/child-observed'))
  same=read(STATE+'/claim');need(same[0]==boot())
  bus('o','call',API,ROOT,API+'.Manager','StopUnit','ss',P,'replace')
  wait(lambda:idle(P))
  now=actor(C,liveunits((C,))[C],['/bin/sh',D+'/child.sh'])
  need(now==same[2] and read(STATE+'/claim')==same)
  take(D+'/finish','done')
  def terminal():
   rr=liveunits((C,)).get(C)
   if rr is None or rr[2:5]!=['loaded','active','exited'] or rr[7]!=0:return False
   p=rr[6]
   return (prop(p,'Unit','InvocationID','ay')==list(bytes.fromhex(now[0]))
       and prop(p,'Service','MainPID','u')==0 and prop(p,'Service','Result','s')=='success'
       and prop(p,'Service','ExecMainCode','i')==1 and prop(p,'Service','ExecMainStatus','i')==0)
  wait(terminal)
 finally:
  failures=[]; safe=set()
  for n in made:
   try:
    if loaded and not idle(n):run(['/usr/bin/systemctl','stop',n],7)
    need(not loaded or idle(n))
    safe.add(n)
   except (OSError,Hold,subprocess.SubprocessError):failures.append('unit-stop')
  for n in safe:
   try:os.unlink(U+n)
   except OSError:failures.append('unit-remove')
  if safe:
   try:run(['/usr/bin/systemctl','daemon-reload'],7)
   except (OSError,Hold,subprocess.SubprocessError):failures.append('reload')
  if safe==set(made):
   for root,names in ((STATE,('request','claim')),(D,('parent.sh','child.sh','probe.py','child-observed','finish','site-ready'))):
    for n in names:
     try:os.unlink(root+'/'+n)
     except FileNotFoundError:pass
     except OSError:failures.append('scratch-remove')
    try:os.rmdir(root)
    except FileNotFoundError:pass
    except OSError:failures.append('scratch-directory')
  need(not failures)
 print('ISOLATED_SCHEDULED_PID1_UNREADY_DEFER_COLD_CHILD_HANDOFF_PARENT_LOSS_OK')
if __name__=='__main__':
 if len(sys.argv)==2:helper(sys.argv[1])
 else:
  need(len(sys.argv)==1);isolated()
