#!/usr/bin/python3
"""Real PID1 + actual Rust writer sequence in one NIC-less disposable guest."""
import functools
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
import hashlib,json,os,re,shutil,sqlite3,subprocess as sp,sys,threading,time
from pathlib import Path
from urllib.parse import urlsplit

MARKER="ts-night-held-writer-pid1-lab-v2"
PIN="e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23"
NAMES=("player-index-sync","seasonal-index-sync","pve-index-sync","arena-index-sync",
 "profile-queue","leaderboard-materialize","publications")
M={"player-index-sync":"regular","seasonal-index-sync":"seasonal","pve-index-sync":"pve","arena-index-sync":"arena"}
PATHS={"regular":"/profile/index.json","pve":"/pve/index.json","arena":"/arena/index.json","seasonal":"/seasonal/index.json"}
ROOT=Path("/run/ts-stage4-pid1-data")
ENV={"PATH":"/usr/bin:/usr/sbin:/bin","LC_ALL":"C","HOME":"/nonexistent"}

def emit_stage4_trace(value):
 with open("/dev/ttyS0","w",encoding="ascii") as f:f.write("STAGE4_TRACE:"+value+"\n")

def need(x,reason):
 if not x:
  emit_stage4_trace("assert_"+(reason if re.fullmatch("[a-z0-9_]{1,60}",reason) else "command_failed"))
  raise RuntimeError(reason)
def cmd(*a):
 q=sp.run(a,env=ENV,capture_output=True,timeout=12)
 need(q.returncode==0,"cmd:" + Path(a[0]).name)
 return q.stdout
def fresh_db(path,sql,*params):
 with sqlite3.connect("file:"+str(path)+"?mode=ro",uri=True) as db:return db.execute(sql,params).fetchall()
def scope_snapshot(dest):
 return [
  fresh_db(dest/"averages.db","SELECT scope,generation FROM average_publication_current ORDER BY scope"),
  fresh_db(dest/"progression.db","SELECT mode,cycle_id,generation FROM progression_population_current ORDER BY mode,cycle_id"),
 ]
def run_real(role,media):
 need(os.geteuid()==0 and Path("/run/ts-stage4-pid1-lab-guest").read_text()==MARKER+"\n","disposable_child_marker")
 state=json.loads((ROOT/"state.json").read_text())
 dest=ROOT/state["case"]
 prev=dest/(role+".attempt")
 with prev.open("x") as f:f.write("1\n")
 bin=media/"tarkov-backend"; worker=media/"tarkov-cohort-worker"
 origin="http://127.0.0.1:38079"; c=state["cycle"]
 ev=dict(PATH="",HOME="/nonexistent",LC_ALL="C",NODE_ENV="test",RUST_PVE_SYNC_TEST_ORIGIN=origin,
  SQLITE_PATH=str(dest/"players.db"),PROGRESSION_SQLITE_PATH=str(dest/"progression.db"),
  PLAYER_INDEX_URL=origin+PATHS["regular"],PVE_PLAYER_INDEX_URL=origin+PATHS["pve"],ARENA_PLAYER_INDEX_URL=origin+PATHS["arena"],
  SEASONAL_CYCLE_ID=c,SEASONAL_STARTS_AT="2020-01-01",SEASONAL_ENABLED="true",
  SEASONAL_UPSTREAM_CONTRACT="direct_profile",SEASONAL_COLLECTION_SOURCE="json_feed",
  SEASONAL_UPSTREAM_FIXTURE_CONFIRMED="true",SEASONAL_PROFILE_URL_TEMPLATE="https://players.tarkov.dev/{mode}/{aid}.json",
  SEASONAL_PROFILE_UPDATED_URL="https://players.tarkov.dev/{mode}/updated.json",
  SEASONAL_PROFILE_INDEX_URL="https://players.tarkov.dev/{mode}/index.json",
  AVERAGE_PUBLICATIONS_ENABLED="false",LEADERBOARD_WARMUP_MAX_PROFILES="1",
  LEADERBOARD_WARMUP_MAX_RUN_MS="10000",LEADERBOARD_WARMUP_MAX_RETRIES="0",
  ARENA_PROFILE_SYNC_MAX_RETRIES="0",REGULAR_PROFILE_SYNC_MAX_RETRIES="0",PVE_PROFILE_SYNC_MAX_RETRIES="0",
  SEASONAL_FEED_MAX_RETRIES="0",TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS="0",
  TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS="0",TARKOVSTATS_NATIVE_REGULAR_RANK_MIN_SAMPLE="6",
  TARKOVSTATS_NATIVE_PVE_RANK_MIN_SAMPLE="6",TARKOVSTATS_NATIVE_ARENA_RANK_MIN_SAMPLE="6",
  TARKOVSTATS_NATIVE_ARENA_LAST_HERO_SAMPLE="6",TARKOVSTATS_NATIVE_ARENA_ARP_SEASON="initial",
  TARKOVSTATS_NATIVE_ARENA_ARP_CONFIRMED="true",TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY="enabled",
  TARKOVSTATS_NATIVE_SEASONAL_RANK_MIN_SAMPLE="6")
 if role in M:
  mode=M[role];args=["sync-nickname-index",mode]
  if mode=="seasonal":args+=["--url",origin+PATHS[mode]]
 elif role=="profile-queue":
  args=["run-native-profile-night",dest/"players.db",dest/"progression.db",dest/"parser.json",dest/"parser.lock"]
  ev["PROFILE_QUEUE_DEADLINE_MS"]=str(time.time_ns()//1_000_000+(15000 if state["case"]=="profile75" else 20000))
 elif role=="leaderboard-materialize":
  args=["run-native-ranks",dest/"players.db",dest/"progression.db",dest/"leaderboards.db"]
 else:
  need(role=="publications","role_scope")
  args=["run-native-publications","--after-complete-night","--without-tempo",dest/"players.db",dest/"progression.db",dest/"averages.db",worker]
 if role=="publications":ev["AVERAGE_PUBLICATIONS_ENABLED"]="true"
 r=sp.run([bin,*args],env=ev,capture_output=True,timeout=65)
 need(len(r.stdout)<=262144,"json_bound")
 receipt=json.loads(r.stdout)
 with (dest/(role+".json")).open("x") as f:json.dump(receipt,f,sort_keys=True)
 return r.returncode

def run_fixture(media):
 emit_stage4_trace('python_entry')
 need(os.geteuid()==0 and Path("/run/ts-stage4-pid1-lab-guest").read_text()==MARKER+"\n","disposable_marker")
 need(Path("/proc/1/comm").read_text().strip()=="systemd","real_pid1")
 links=json.loads(cmd("/usr/sbin/ip","-j","link","show"))
 need({x["ifname"] for x in links}=={"lo"},"no_nic")
 cmd("/usr/sbin/ip","link","set","lo","up")
 need(not cmd("/usr/sbin/ip","route","show","default").strip() and
      not cmd("/usr/sbin/ip","-6","route","show","default").strip(),"no_guest_routes")
 helper=media/"held-night-writer.py"
 b=helper.read_bytes()
 need(hashlib.sha256(b).hexdigest()==PIN and 0<len(b)<=16384,"helper_hash")
 h={"__name__":"one_nightly_writer_pid1_fixture"}
 exec(compile(b,"pinned_writer_component","exec"),h)
 cycle=(media/"cycle").read_text().strip()
 need(re.fullmatch("[a-z0-9][a-z0-9-]{0,40}",cycle) is not None,"cycle")
 ROOT.mkdir(mode=0o700)
 mode={"case":"all","version":0}
 hits=[]
 class Upstream(BaseHTTPRequestHandler):
  def log_message(self,*a):pass
  def do_GET(self):
   q=urlsplit(self.path).path
   if q in PATHS.values():
    data=json.dumps({str(a):f"Synth{a:03d}" for a in range(1,62)}).encode()
   elif q.endswith("/updated.json"):
    if q=="/pve/updated.json" and mode["case"]=="profile75":
     hits.append((mode["case"],q,503));self.send_response(503);self.end_headers();return
    data=json.dumps({"1":mode["version"]}).encode() if q=="/profile/updated.json" and mode["case"]=="all" else b"{}"
   elif q=="/profile/1.json" and mode["case"]=="all":
    data=json.dumps({"aid":1,"updated":mode["version"],"info":{"nickname":"FreshFixture101","side":"Usec","experience":30400},
     "pmcStats":{"eft":{"totalInGameTime":82000,"overAllCounters":{"Items":[
      {"Key":["Sessions","Pmc"],"Value":9},{"Key":["Deaths"],"Value":2},{"Key":["Kills"],"Value":10},
      {"Key":["KilledPmc"],"Value":1},{"Key":["ExitStatus","Survived","Pmc"],"Value":7}]}}},"achievements":{"x":12}}).encode()
   elif q=="/regular/items":
    data=b'{"data":{"playerLevels":[{"level":1,"exp":0},{"level":2,"exp":1000}]}}'
   else:
    hits.append((mode["case"],q,404));self.send_response(404);self.end_headers();return
   hits.append((mode["case"],q,200));self.send_response(200);self.send_header("Content-Length",str(len(data)));self.end_headers();self.wfile.write(data)
 site=ThreadingHTTPServer(("127.0.0.1",38079),Upstream)
 threading.Thread(target=site.serve_forever,daemon=True).start()
 try:
  for role in NAMES:
   leaf=Path("/run/systemd/system/tarkovstats-"+role+".service")
   with leaf.open("x") as w:
    w.write("[Unit]\nDescription=Disposable nightly test\n"
            "[Service]\nType=oneshot\nRemainAfterExit=no\n"
            f"ExecStart=/usr/bin/python3 -I -B {media}/guest.py --one-synthetic-child {role} {media}\n"
            "TimeoutStartSec=75s\nRestart=no\n")
  emit_stage4_trace("units_reload")
  cmd("/usr/bin/systemctl","--system","daemon-reload")
  emit_stage4_trace("units_ready")
  seen_jobs=set();seen_invoke=set()
  for case in ("all","profile75"):
   mode["case"]=case;dest=ROOT/case;dest.mkdir(mode=0o700)
   for name in ("players.db","progression.db","averages.db"):
    s=media/name
    need(s.is_file() and 0<s.stat().st_size<=16777216,"sqlite_media")
    file=dest/name;shutil.copyfile(s,file)
   with sqlite3.connect(dest/"leaderboards.db") as db:db.execute("PRAGMA user_version=1")
   mode["version"]=(time.time_ns()//1_000_000_000-30)*1000
   for source,profile_mode in (("players","regular"),("mode_players WHERE mode='pve'","pve")):
    current=fresh_db(dest/"players.db","SELECT aid,profile_updated_at FROM "+source+" ORDER BY aid")
    history=fresh_db(dest/"progression.db","SELECT aid,MAX(profile_updated_at) FROM progression_snapshots WHERE mode=? AND cycle_id='persistent' GROUP BY aid ORDER BY aid",profile_mode)
    need(len(current)==61 and current==history and 0<current[0][1]<mode["version"],"fixture_no_persistent_backlog")
   before=scope_snapshot(dest)
   (ROOT/"state.json").write_text(json.dumps({"case":case,"cycle":cycle}))
   trace=[]
   for role in NAMES:
    emit_stage4_trace(case+"_"+role.replace("-","_")+"_start")
    try:
     x=h["run_writer"](role,lambda:None,time.monotonic_ns()+75_000_000_000)
     emit_stage4_trace(case+"_"+role.replace("-","_")+"_done")
    except h["WriterFailed"] as failed:
     if role=="profile-queue":
      emit_stage4_trace("profile_child_status_"+str(failed.witness["status"]))
      p=dest/"profile-queue.json"
      if p.is_file() and 0<p.stat().st_size<=262144:
       report=json.loads(p.read_bytes())
       phase=report.get("phase")
       reason=report.get("reason")
       emit_stage4_trace("profile_phase_"+(phase if phase in ("collectors","complete","parser_refresh") else "unclassified"))
       emit_stage4_trace("profile_reason_"+(reason if reason in ("signal","deadline","incomplete","complete","refresh_failed") else "unclassified"))
       summary=report.get("collectors")
       states=summary.get("modes") if type(summary)is dict else None
       for name in ("arena","regular","pve","seasonal"):
        data=states.get(name) if type(states)is dict else None
        if type(data) is dict:
         def metric(key,cap):
          val=data.get(key)
          return str(val) if type(val)is int and 0<=val<=cap else "x"
         emit_stage4_trace("profile_mode_"+name+"_"+("complete" if data.get("complete") is True else "pending")+
           "_"+metric("code",255)+"_"+metric("feedHttpStatus",599)+"_"+metric("backlog",1000000)+"_"+metric("errors",1000000))
      else:emit_stage4_trace("profile_report_missing")
      emit_stage4_trace("profile_fresh_get_"+("yes" if (case,"/profile/1.json",200) in hits else "no"))
     need(case=="profile75" and role=="profile-queue","unexpected_actual_writer_failure")
     z=failed.witness
     need(z["code"]==1 and z["status"]==75 and z["job"] not in seen_jobs and z["invocation"] not in seen_invoke,
          "actual_profile75_while_same_ref")
     break
    need(x["job"] not in seen_jobs and x["invocation"] not in seen_invoke,"unique_actual_jobs")
    seen_jobs.add(x["job"]);seen_invoke.add(x["invocation"]);trace.append(role)
    if role in M:
     kind=M[role]
     if kind=="seasonal":
      found=fresh_db(dest/"progression.db","SELECT nickname FROM seasonal_player_index WHERE cycle_id=? AND aid=1",cycle)
     else:
      table={"regular":"player_index","pve":"pve_player_index","arena":"arena_player_index"}[kind]
      found=fresh_db(dest/"players.db","SELECT nickname FROM "+table+" WHERE aid=1")
     need(found==[("Synth001",)],"actual_committed_index_before_profiles")
   need(set(q for k,q,v in hits if k==case and v==200)>=set(PATHS.values()),"all_actual_index_fetches")
   need(all((dest/(role+".attempt")).exists() for role in NAMES[:5]),"actual_five_attempts")
   if case=="profile75":
    need(trace==list(NAMES[:4]) and (case,"/pve/updated.json",503) in hits and
         not any(c==case and re.fullmatch(r"/(?:profile|pve|arena|seasonal|pvp-season)/[0-9]+\.json",q) for c,q,_ in hits),"real_503_and_stop")
    need(fresh_db(dest/"players.db","SELECT nickname FROM player_index WHERE aid=1")==[("Synth001",)],"negative_regular_search_unchanged")
    need(scope_snapshot(dest)==before and not any((dest/(role+".attempt")).exists() for role in NAMES[5:]),"old_results_unmodified")
    z=json.loads((dest/"profile-queue.json").read_text())
    need(z.get("ok") is False and z.get("phase")=="collectors","actual_incomplete_profile_receipt")
   else:
    z=json.loads((dest/"profile-queue.json").read_text())
    need(trace==list(NAMES) and z.get("ok") is True and z["collectors"]["collectorsComplete"] is True,"actual_complete_profile")
    need([(q,status) for c,q,status in hits if c==case and re.fullmatch(r"/(?:profile|pve|arena|seasonal|pvp-season)/[0-9]+\.json",q)]==[("/profile/1.json",200)] and
         fresh_db(dest/"players.db","SELECT nickname,profile_updated_at FROM players WHERE aid=1")==[("FreshFixture101",mode["version"])],
         "actual_changed_profile_seen_before_publication")
    need(fresh_db(dest/"players.db","SELECT nickname FROM player_index WHERE aid=1")==[("FreshFixture101",)],"positive_search_nickname_changed")
    rank=json.loads((dest/"leaderboard-materialize.json").read_text())
    need(rank.get("ok") is True and len(fresh_db(dest/"leaderboards.db","SELECT scope,generation FROM leaderboard_current"))==13,"actual_rank_generations")
    need(fresh_db(dest/"leaderboards.db","SELECT m.nickname,m.source_updated_at FROM leaderboard_members m JOIN leaderboard_current c USING(scope,generation) WHERE m.scope='regular' AND m.aid=1")==[("FreshFixture101",mode["version"])],
         "changed_profile_reaches_current_regular_rank")

    pub=json.loads((dest/"publications.json").read_text());after=scope_snapshot(dest)
    need(pub.get("ok") is True and [r["phase"] for r in pub["phases"]]==["averages","progression"],"only_wanted_publications")
    for old,new,count in zip(before,after,(4,3)):
     need(len(old)==len(new)==count and all(x[:-1]==y[:-1] and x[-1]<y[-1] for x,y in zip(old,new)),"actual_fresh_sqlite_generations")
  print("STAGE4_PID1_REAL_RUST_ALL_AND_PROFILE75_SKIPS_PUBLICATION")
 finally:
  site.shutdown();site.server_close()

if __name__=="__main__":
 if len(sys.argv)==4 and sys.argv[1]=="--one-synthetic-child" and sys.argv[2] in NAMES:
  raise SystemExit(run_real(sys.argv[2],Path(sys.argv[3])))
 need(len(sys.argv)==3 and sys.argv[1]=="--one-integrated-nicless-night","literal_mode")
 try:run_fixture(Path(sys.argv[2]))
 except Exception as e:
  emit_stage4_trace("error_"+("held_writer" if type(e).__name__ in ("WitnessHold","WriterFailed") else "subprocess_timeout" if isinstance(e,sp.TimeoutExpired) else "sqlite" if isinstance(e,sqlite3.Error) else "fixture"))
  raise
