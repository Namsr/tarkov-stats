#!/usr/bin/env python3
"""Synthetic split rollback on a private GitHub-hosted Docker runner."""
import argparse,contextlib,fcntl,hashlib,json,os,pathlib,re,sqlite3,subprocess,tempfile,time
from private_fixture_context import (DOCKER, LABEL, Rejected, docker_environment, empty_project, private_context, require_legacy_images)
P=argparse.ArgumentParser()
for n in ('current-id','rollback-id','candidate-id','caddy-id'):P.add_argument('--'+n,required=True)
P.add_argument('--current-config-id')
P.add_argument('--rollback-config-id')
P.add_argument('--caddyfile',type=pathlib.Path,required=True)
P.add_argument('--native-candidate',action='store_true',help='require no Node, matched worker, and v2 backup restore')
P.add_argument('--private-attested',action='store_true',help='explicit reviewed local synthetic fixture only')
P.add_argument('--render-only',action='store_true',help='emit synthetic compose/Caddy inputs without Docker')
A=P.parse_args()
for n in ('current_id','rollback_id','candidate_id','caddy_id','current_config_id','rollback_config_id'):
 value=getattr(A,n)
 if value is not None and not re.fullmatch(r'sha256:[a-f0-9]{64}',value):P.error(n+' must be an immutable SHA256')
ctx=None
sandbox_env=None
if not __debug__:
 P.error('fixture assertions must not be disabled')
if A.private_attested:
 if A.render_only: P.error('render-only needs no private fixture authority')
 try:ctx=private_context()
 except (Rejected,OSError,ValueError,TypeError):P.error('private fixture context did not match a reviewed local engine')
 if A.candidate_id!=ctx['image']: P.error('candidate ID differs from the private receipt')
 try:require_legacy_images(pathlib.Path.cwd(),(A.current_id,A.current_config_id,A.rollback_id,A.rollback_config_id,A.caddy_id))
 except (Rejected,OSError,ValueError):P.error('private rollback does not match the fixed legacy/Caddy fixtures')
 if A.caddyfile.resolve()!=pathlib.Path('ops/Caddyfile').resolve(): P.error('use only the reviewed checkout legacy Caddyfile')
elif not A.render_only and (os.environ.get('GITHUB_ACTIONS')!='true' or os.environ.get('RUNNER_ENVIRONMENT')!='github-hosted'):
 P.error('use a hosted runner or explicit reviewed private fixture; --render-only is safe locally')
D=DOCKER
def sh(args,*,env=None,check=True):
 r=subprocess.run(args,env=env if env is not None else sandbox_env,text=True,stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=140)
 if check and r.returncode:raise RuntimeError(f'{args[0]} returned {r.returncode}: {r.stderr[-4000:]}')
 return r
def prepare_fixture(path):
 path.mkdir(mode=0o777); path.chmod(0o777)
 names=['players','bans','progression','community-reports','admin-analytics','leaderboards','average-publications','achievement-tempo']
 for name in names:
  f=path/(name+'.db')
  with sqlite3.connect(f) as c:
   c.execute('CREATE TABLE gate_marker(name TEXT PRIMARY KEY)')
   c.execute('INSERT INTO gate_marker VALUES(?)',(name,))
   if name=='admin-analytics':
    c.executescript('''
     CREATE TABLE axis_archive_state(id INTEGER PRIMARY KEY, updated_at INTEGER, complete INTEGER);
     INSERT INTO axis_archive_state VALUES(1,1797240000000,1);
     CREATE TABLE axis_league_snapshot(id INTEGER PRIMARY KEY,payload TEXT);
     CREATE TABLE axis_archive_seasons(id INTEGER PRIMARY KEY,payload TEXT);
     INSERT INTO axis_archive_seasons VALUES(1,'[{"id":"current","startsAt":0}]');
     CREATE TABLE axis_archive_matches(number INTEGER PRIMARY KEY,payload TEXT);
     CREATE TABLE axis_match_kda(match_number INTEGER,discord_id TEXT,kills INTEGER,deaths INTEGER,assists INTEGER);
    ''')
    game={'number':1,'time':1797240000000,'queueId':'1343726040421367842','winner':0,'teams':[{'players':[{'id':'synthetic-a','name':'Synthetic A'}]},{'players':[{'id':'synthetic-b','name':'Synthetic B'}]}]}
    c.execute('INSERT INTO axis_archive_matches VALUES(1,?)',(json.dumps(game),))
  f.chmod(0o666)
 return names
def make_files(root,tags,project):
 src=A.caddyfile.read_text()
 tuned=src.replace('{','{\n admin off\n persist_config off\n auto_https off\n',1)
 tuned=re.sub(r'^tarkovstats\.(ru|online), www\.tarkovstats\.\1 \{',lambda m:f'http://tarkovstats.{m[1]}:8080 {{',tuned,flags=re.M)
 assert src!=tuned and 'http://tarkovstats.ru:8080' in tuned and 'http://tarkovstats.online:8080' in tuned
 c=root/'Caddyfile';c.write_text(tuned);c.chmod(0o644)
 web='const h=require("node:http"); h.createServer((q,s)=>s.end("legacy-next-marker")).listen(3000,"0.0.0.0");'
 h={'labels':{LABEL:project},'read_only':True,'cap_drop':['ALL'],'security_opt':['no-new-privileges:true'],'pids_limit':128}
 api_env={'RUST_API_BIND':'0.0.0.0:3001','NODE_ENV':'production','ARENA_UI_UPSTREAM':'web:3000','RUST_REQUIRE_COHORT_CONTRACT':'${GATE_WORKER_CONTRACT}','RUST_COHORT_BIN':'${GATE_WORKER}',
  'SQLITE_PATH':'/data/players.db','PROGRESSION_SQLITE_PATH':'/data/progression.db','BANS_SQLITE_PATH':'/data/bans.db','ADMIN_ANALYTICS_SQLITE_PATH':'/data/admin-analytics.db','AVERAGE_PUBLICATION_SQLITE_PATH':'/data/average-publications.db','LEADERBOARD_SQLITE_PATH':'/data/leaderboards.db','ACHIEVEMENT_TEMPO_SQLITE_PATH':'/data/achievement-tempo.db'}
 compose={'networks':{'default':{'internal':True}},'services':{
  'web':{**h,'image':tags['current'],'pull_policy':'never','entrypoint':['node','-e',web],'tmpfs':['/tmp:rw,noexec']},
  'rust-api':{**h,'image':'${GATE_IMAGE}','pull_policy':'never','user':'1001:1001','entrypoint':['${GATE_BIN}'],'environment':api_env,'mem_limit':'768m','cpus':1,'tmpfs':['/tmp:rw,noexec'],'volumes':['${GATE_DATA}:/data','./staged:/staged']},
  # Match the single capability in production Compose. The packaged Caddy
  # executable has a file capability and cannot exec if it is out of bounds.
  'caddy':{**h,'cap_add':['NET_BIND_SERVICE'],'image':tags['caddy'],'pull_policy':'never','entrypoint':['caddy','run','--config','/etc/caddy/Caddyfile','--adapter','caddyfile'],'environment':{'AXIS_STATISTICS_API_UPSTREAM':'rust-api:3001','GOMEMLIMIT':'128MiB'},'tmpfs':['/tmp','/data','/config'],'volumes':['./Caddyfile:/etc/caddy/Caddyfile:ro']}
 }}
 f=root/'compose.json';f.write_text(json.dumps(compose,indent=2))
 return f
with tempfile.TemporaryDirectory(prefix='tarkov-compose-axis-',dir=ctx['scratch'] if ctx else None) as name, contextlib.ExitStack() as cleanup:
 root=pathlib.Path(name); root.chmod(0o755)
 if ctx:sandbox_env=docker_environment(root)
 init=root/'fixture'; names=prepare_fixture(init)
 backup=root/'staged';backup.mkdir(mode=0o777);backup.chmod(0o777)
 project='tk-axis-'+hashlib.sha256(name.encode()).hexdigest()[:12]
 tags={n:f'{project}-{n}:local' for n in ('current','candidate','rollback','caddy')}
 f=make_files(root,tags,project)
 env={**(sandbox_env if ctx else os.environ),'GATE_DATA':str(init)}
 def phase(key):
  new=key=='candidate' and A.native_candidate
  values=(tags[key],'/app/tarkov-backend' if new else '/app/rust/backend/target/release/tarkov-backend',
          '/app/tarkov-cohort-worker' if new else '/app/rust/cohort-worker/target/release/tarkov-cohort-worker',str(new).lower())
  env.update(zip(('GATE_IMAGE','GATE_BIN','GATE_WORKER','GATE_WORKER_CONTRACT'),values))
 phase('current')
 if A.render_only:
  print(f.read_text());raise SystemExit(0)
 def local_docker(*args,check=True):return sh(D+list(args),check=check)
 empty_project(local_docker,project)
 def cleanup_tag(tag, identity):
  seen=sh(D+['image','inspect','--format','{{.Id}}',tag],check=False)
  if seen.returncode==0 and seen.stdout.strip()==identity:
   sh(D+['image','rm',tag],check=False)
 for k in ('current','candidate','rollback','caddy'):
  identity=getattr(A,k+'_id')
  fallback=getattr(A,k+'_config_id',None)
  target=identity
  if sh(D+['image','inspect',target],check=False).returncode:
   assert fallback,('expected image is not loaded',k,identity)
   assert sh(D+['image','inspect','--format','{{.Id}}',fallback]).stdout.strip()==fallback
   target=fallback
  identity=sh(D+['image','inspect','--format','{{.Id}}',target]).stdout.strip()
  assert re.fullmatch(r'sha256:[a-f0-9]{64}',identity)
  if ctx:
   tags[k]=identity  # preloaded private images never need a tag or image rm
  else:
   assert sh(D+['image','inspect',tags[k]],check=False).returncode
   sh(D+['tag',identity,tags[k]])
   cleanup.callback(cleanup_tag,tags[k],identity)
 if ctx:
  f=make_files(root,tags,project)
  phase('current')
 def compose(*args,check=True):
  return sh(D+['compose','--project-name',project,'--file',str(f)]+list(args),env=env,check=check)
 # The legacy fixture image already includes Node. Use a typed status from
 # Node's HTTP parser on the same isolated Compose network, not output-format
 # assumptions about the Caddy base image's BusyBox wget.
 probe = """const http = require("node:http");
 const [path, host] = process.argv.slice(1);
 const req = http.request({hostname:"caddy",port:8080,path,
   headers:{Host:host,Connection:"close"}}, res => {
   let length=0; const chunks=[];
   res.on("data", chunk => {
     length+=chunk.length;
     if (length>1048576) req.destroy(new Error("fixture response exceeds 1 MiB"));
     else chunks.push(chunk);
   });
   res.on("end",()=>process.stdout.write(JSON.stringify({
     status:res.statusCode,body:Buffer.concat(chunks).toString("utf8")})));
 });
 req.setTimeout(3000,()=>req.destroy(new Error("fixture HTTP timeout")));
 req.on("error",err=>{console.error(err.message);process.exitCode=2;});
 req.end();"""
 def request(path,host):
  r=compose('exec','-T','web','node','-e',probe,path,host,check=False)
  if r.returncode:return 0,r.stderr[-600:]
  reply=json.loads(r.stdout)
  assert isinstance(reply['status'],int) and 100<=reply['status']<=599
  return reply['status'],reply['body']
 def verify(key):
  for host in ('tarkovstats.ru','tarkovstats.online'):
   for _ in range(40):
    code,body=request('/api/axis-league/statistics?season=current',host)
    if code==200:break
    time.sleep(.2)
   assert code==200,(key,host,code,body[-400:])
   doc=json.loads(body);assert doc.get('available') is True and doc['totals']['matches']==1 and doc['totals']['players']==2,host
 try:
  assert sh(D+['run','--rm','--network','none','--read-only','--cap-drop','ALL','--cap-add','NET_BIND_SERVICE',
               '--security-opt','no-new-privileges','--entrypoint','caddy',
               tags['caddy'],'version']).stdout.startswith('v2.11.4 ')
  compose('up','-d','web','caddy')
  for key in ('current','candidate'):
   phase(key)
   compose('up','-d','--force-recreate','--no-deps','rust-api')
   verify(key)
   print(key+' AXIS exact response on both host routes',flush=True)
  if A.native_candidate:
   compose('exec','-T','rust-api','sh','-ec','! command -v node')
   boot=compose('logs','rust-api')
   assert 'native_worker_contract' in boot.stdout+boot.stderr
   lock=root/'writer.lock'
   with lock.open('w') as held:
    fcntl.flock(held,fcntl.LOCK_EX|fcntl.LOCK_NB)
    assert sh(['flock','-n','-E','75',str(lock),'false'],check=False).returncode==75
    compose('exec','-T','rust-api','/app/tarkov-backend','archive-sqlite-backup-set','--with-publications','/data','/staged/backup-synthetic','0')
   compose('exec','-T','rust-api','/app/tarkov-backend','restore-sqlite-backup-set','/staged/backup-synthetic','/staged/restore-synthetic','0')
   restored=backup/'restore-synthetic'
   for db in names:
    with sqlite3.connect(f'file:{restored}/{db}.db?mode=ro',uri=True) as c:
     assert c.execute('SELECT name FROM gate_marker').fetchone()==(db,)
   env['GATE_DATA']=str(restored)
   print('archive/restore verified all 8 synthetic DBs',flush=True)
  compose('stop','rust-api')
  for host in ('tarkovstats.ru','tarkovstats.online'):
   assert request('/api/axis-league/statistics',host)[0]==502
   assert 'legacy-next-marker' in request('/probe-legacy',host)[1]
  phase('rollback')
  compose('up','-d','--force-recreate','--no-deps','rust-api')
  verify('rollback')
  compose('restart','caddy')
  verify('rollback after Caddy restart')
  print('rollback and Caddy restart preserve native AXIS; failed candidate did not reach legacy',flush=True)
 except (Exception, KeyboardInterrupt):
  # All services here use synthetic fixtures and a fresh isolated project.
  for diagnostic in (('ps','--all'),('logs','--no-color','--tail','60','caddy','rust-api','web')):
   result=compose(*diagnostic,check=False)
   print(result.stdout+result.stderr,flush=True)
  raise
 finally:
  compose('down','--timeout','5',check=False)
