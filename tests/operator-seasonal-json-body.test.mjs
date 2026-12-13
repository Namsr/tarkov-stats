import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";

const shim = (name) => ({ shortCircuit: true, url: pathToFileURL(resolve(`tests/fixtures/${name}`)).href });

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "@/lib/operator-auth") return shim("operator-auth-shim.mjs");
    if (specifier === "next/cache") return shim("next-cache-shim.mjs");
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const { POST: postProfileSync } = await import("../app/api/operator/seasonal/profile-sync/route.ts");
const { POST: postRefresh } = await import("../app/api/operator/seasonal/refresh/route.ts");
const { POST: postRun } = await import("../app/api/operator/seasonal/run/route.ts");

const BASE_ENV = {
  SEASONAL_CYCLE_ID: "test-cycle",
  SEASONAL_STARTS_AT: "2020-01-01T00:00:00Z",
  SEASONAL_UPSTREAM_CONTRACT: "game_mode",
  SEASONAL_ENABLED: "true",
  SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/{mode}/{aid}.json",
};

// The gates read `process.env` per call, so each route gets the source it needs:
// profile-sync only serves the JSON feed, and run refuses to serve it.
const ROUTES = [
  ["profile-sync", postProfileSync, {
    SEASONAL_COLLECTION_SOURCE: "json_feed",
    SEASONAL_UPSTREAM_FIXTURE_CONFIRMED: "true",
    SEASONAL_PROFILE_UPDATED_URL: "https://players.tarkov.dev/updated.json",
    SEASONAL_PROFILE_INDEX_URL: "https://players.tarkov.dev/index.json",
  }],
  ["refresh", postRefresh, { SEASONAL_COLLECTION_SOURCE: "operator" }],
  ["run", postRun, { SEASONAL_COLLECTION_SOURCE: "operator" }],
];

// `Request.json()` resolves for a bare `null` body, so these used to reach the
// field reads as `null` and threw a TypeError outside the 400 handler.
const NON_OBJECT_BODIES = ["null", "42", '"seasonal"', "true"];

for (const [name, post, env] of ROUTES) {
  for (const body of NON_OBJECT_BODIES) {
    test(`the operator seasonal ${name} route rejects a ${body} body with 400`, async () => {
      Object.assign(process.env, BASE_ENV, env);
      const response = await post(new Request("http://localhost/api/operator/seasonal/x", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body,
      }));
      assert.equal(response.status, 400);
      assert.deepEqual(await response.json(), { error: "Invalid JSON" });
    });
  }
}

test("native Seasonal operator performs a version-checked capture without Node", async (t) => {
  if(!process.env.RUST_BACKEND_BIN || process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return t.skip("debug backend and loopback fixture flag required");
  const {mkdtemp,readFile,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {DatabaseSync}=await import("node:sqlite");
  const {createServer}=await import("node:http");
  const {createSqliteSeasonalStore,upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const {startRustBackend}=await import("./fixtures/rust-seasonal-http.mjs");
  const dir=await mkdtemp(join(tmpdir(),"native-seasonal-operator-"));
  const path=join(dir,"progression.db"), publicPath=join(dir,"players.db"), avgPath=join(dir,"average.db");
  const db=new DatabaseSync(path), players=new DatabaseSync(publicPath), avg=new DatabaseSync(avgPath);
  const fixture=JSON.parse(await readFile(new URL("fixtures/seasonal-direct-profile.json",import.meta.url),"utf8"));
  const now=Date.now();
  const cycle={mode:"seasonal",cycleId:"native-operator-test",startsAt:fixture.updated-100*86_400_000,
      endsAt:now+86400_000,upstreamContract:"direct_profile",enabled:false};
  const calls=[];
  let state="good";
  const upstream=createServer((req,res)=>{
    const url=new URL(req.url,"http://127.0.0.1");
    calls.push({path:url.pathname,cache:req.headers["cache-control"],auth:req.headers.authorization??null,version:url.searchParams.getAll("v")});
    if(state==="redirect"){res.writeHead(302,{location:"/unexpected"}).end();return;}
    if(state==="missing"){res.writeHead(404).end();return;}
    if(state==="broken"){res.end("{");return;}
    if(state==="wrong-account"){res.end(JSON.stringify({...fixture,aid:999999}));return;}
    res.end(JSON.stringify(fixture));
  });
  try{
    createSqliteSeasonalStore(db);
    upsertSqliteSeasonCycle(db,cycle);
    players.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
    players.prepare("INSERT INTO players VALUES(?,775)").run(fixture.aid);
    avg.exec("CREATE TABLE average_publication_state(scope TEXT PRIMARY KEY,dirty_at INTEGER)");
    await new Promise(resolve=>upstream.listen(0,"127.0.0.1",resolve));
    const token="local test token only for fixture auth 028457";
    const env={PATH:"",NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+upstream.address().port,
      PROFILE_REFRESH_SECRET:token,PROGRESSION_SQLITE_PATH:path,SQLITE_PATH:publicPath,
      AVERAGE_PUBLICATIONS_ENABLED:"true",AVERAGE_PUBLICATION_SQLITE_PATH:avgPath,SEASONAL_ENABLED:"false",
      SEASONAL_CYCLE_ID:cycle.cycleId,SEASONAL_STARTS_AT:String(cycle.startsAt),SEASONAL_ENDS_AT:String(cycle.endsAt),
      SEASONAL_UPSTREAM_CONTRACT:"game_mode",SEASONAL_COLLECTION_SOURCE:"json_feed",SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"true",
      SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/{mode}/{aid}.json",
      SEASONAL_PROFILE_UPDATED_URL:"https://players.tarkov.dev/{mode}/updated.json",SEASONAL_PROFILE_INDEX_URL:"https://players.tarkov.dev/{mode}/index.json"};
    const backend=await startRustBackend(env);
    const disabled=await startRustBackend({...env,SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"false"});
    try{
      const route="/api/operator/seasonal/profile-sync";
      const request={aid:fixture.aid,cycleId:cycle.cycleId,expectedUpdatedAt:fixture.updated};
      const send=async(body,secret=token,server=backend)=>{
        const res=await fetch(server.base+route,{
          method:"POST",headers:{Authorization:"Bearer "+secret,"Content-Type":"application/json"},
          body:typeof body==="string"?body:JSON.stringify(body),signal:AbortSignal.timeout(5000),
        });
        assert.equal(res.headers.get("cache-control"),"no-store");
        assert.equal(res.headers.get("referrer-policy"),"no-referrer");
        return [res.status,await res.json()];
      };
      assert.deepEqual(await send(request,"invalid"),[401,{error:"Unauthorized"}]);
      assert.deepEqual(await send(request,token,disabled),[404,{error:"Seasonal JSON feed unavailable"}]);
      assert.deepEqual(await send("null"),[400,{error:"Invalid JSON"}]);
      assert.deepEqual(await send("[]"),[400,{error:"Invalid Seasonal capture"}]);
      assert.deepEqual(await send({...request,cycleId:"other"}),[400,{error:"Invalid Seasonal capture"}]);
      assert.deepEqual(calls,[]);
      state="missing";
      assert.deepEqual(await send(request),[404,{error:"Seasonal profile not found"}]);
      state="redirect";
      assert.deepEqual(await send(request),[502,{error:"Failed to fetch Seasonal profile"}]);
      assert.ok(!calls.some(c=>c.path==="/unexpected"));
      state="broken";
      assert.deepEqual(await send(request),[502,{error:"Invalid Seasonal profile payload"}]);
      state="wrong-account";
      assert.deepEqual(await send(request),[502,{error:"Seasonal profile account mismatch"}]);
      state="good";
      assert.deepEqual(await send({...request,expectedUpdatedAt:fixture.updated+1}),[409,{error:"Seasonal profile is older than requested version"}]);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n,0);
      db.exec("CREATE TRIGGER simulated_operator_rollback BEFORE INSERT ON scan_candidates BEGIN SELECT RAISE(ABORT,'abort captures'); END");
      assert.deepEqual(await send(request),[503,{error:"Seasonal profile storage unavailable"}]);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n,0);
      assert.equal(avg.prepare("SELECT COUNT(*) AS n FROM average_publication_state").get().n,0);
      db.exec("DROP TRIGGER simulated_operator_rollback");
      assert.deepEqual(await send(request),[200,{state:"updated",profileUpdatedAt:fixture.updated,capture:{inserted:true,status:"baseline"}}]);
      const dirty=avg.prepare("SELECT dirty_at FROM average_publication_state WHERE scope=?").get("seasonal:"+cycle.cycleId).dirty_at;
      assert.ok(dirty>=now);
      assert.equal(db.prepare("SELECT lifetime_pvp_hours FROM scan_candidates WHERE aid=?").get(fixture.aid).lifetime_pvp_hours,775);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM scan_members WHERE aid=? AND active=1").get(fixture.aid).n,1);
      assert.deepEqual(await send(request),[200,{state:"duplicate",profileUpdatedAt:fixture.updated,capture:{inserted:false,status:"duplicate"}}]);
      assert.equal(avg.prepare("SELECT dirty_at FROM average_publication_state WHERE scope=?").get("seasonal:"+cycle.cycleId).dirty_at,dirty);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n,1);
      assert.ok(calls.every(c=>c.path==="/pvp-season/"+fixture.aid+".json"&&c.auth===null&&c.cache.includes("no-store")&&c.version.length===1));
      assert.equal(new Set(calls.map(c=>c.version[0])).size,calls.length);
    } finally {await disabled.stop();await backend.stop();}
  } finally {
    upstream.closeAllConnections();upstream.close();db.close();players.close();avg.close();
    try { await rm(dir,{recursive:true,force:true}); } catch { }
  }
});

test("native Seasonal ban confirmation preserves the existing lease and cycle boundaries", async(t)=>{
  if(!process.env.RUST_BACKEND_BIN)return t.skip("full Rust backend required");
  const {mkdtemp,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {DatabaseSync}=await import("node:sqlite");
  const {createSqliteSeasonalStore,upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const {createSqliteSeasonalOperatorStore}=await import("../lib/seasonal/operator.ts");
  const {startRustBackend}=await import("./fixtures/rust-seasonal-http.mjs");
  const root=await mkdtemp(join(tmpdir(),"native-seasonal-ban-")),path=join(root,"history.db");
  const db=new DatabaseSync(path),reference=new DatabaseSync(":memory:");
  const now=Date.now();
  const token="synthetic active lease fixture token only";
  const cycleId="ban-fixture-cycle", owner="operator-fixture";
  const payload={aid:9711,runId:1,taskId:1,owner,cycleId,evidence:"tarkov_dev_name_search_absence"};
  const cycle={mode:"seasonal",cycleId,startsAt:now-86_400_000,endsAt:now+86_400_000,enabled:true,upstreamContract:"direct_profile"};
  const refOp=()=>{
    const op=createSqliteSeasonalOperatorStore(reference);
    return op.confirmBanned({...payload,now});
  };
  const setup=async(sqlite)=>{
    const store=createSqliteSeasonalStore(sqlite);
    upsertSqliteSeasonCycle(sqlite,cycle);
    upsertSqliteSeasonCycle(sqlite,{...cycle,cycleId:"old-cycle"});
    for(const id of [cycleId,"old-cycle"]){
      await store.upsertProfile({mode:"seasonal",cycleId:id,aid:payload.aid,nickname:"fixture",profileUpdatedAt:now,
        lastAccessAt:now,lifetimePvpHours:30,counters:{experience:0,pmcRaids:0,scavRaids:0,pmcSurvived:0,
          pmcDeaths:0,pmcKills:0,killedPmc:0}},now);
      sqlite.prepare("INSERT INTO scan_members(mode,cycle_id,aid,joined_at) VALUES('seasonal',?,?,?)").run(id,payload.aid,now);
    }
    sqlite.prepare("INSERT INTO scan_runs(id,mode,cycle_id,owner,state,started_at,updated_at) VALUES(1,'seasonal',?,?,'running',?,?)").run(cycleId,owner,now,now);
    sqlite.prepare("INSERT INTO scan_tasks(id,mode,cycle_id,aid,kind,priority,state,lease_owner,leased_until,available_at,created_at,updated_at) VALUES (1,'seasonal',?,?,'ban_check',1,'leased',?,?,?,?,?)").run(cycleId,payload.aid,owner,now+60_000,now,now,now);
  };
  try{
    await setup(db);await setup(reference);
    const env={PATH:"",NODE_ENV:"test",PROFILE_REFRESH_SECRET:token,PROGRESSION_SQLITE_PATH:path,
      SEASONAL_CYCLE_ID:cycleId,SEASONAL_ENABLED:"true",SEASONAL_COLLECTION_SOURCE:"operator",
      SEASONAL_STARTS_AT:String(cycle.startsAt),SEASONAL_ENDS_AT:String(cycle.endsAt),
      SEASONAL_UPSTREAM_CONTRACT:"direct_profile",SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json"};
    const backend=await startRustBackend(env);
    const gated=await startRustBackend({...env,SEASONAL_ENABLED:"false"});
    try{
      const send=async(body=payload,secret=token,app=backend)=>{
        const response=await fetch(app.base+"/api/operator/seasonal/ban",{
          method:"POST",headers:{Authorization:"Bearer "+secret,"Content-Type":"application/json"},
          body:JSON.stringify(body),signal:AbortSignal.timeout(5000),
        });
        assert.equal(response.headers.get("cache-control"),"no-store");
        assert.equal(response.headers.get("referrer-policy"),"no-referrer");
        return [response.status,await response.json()];
      };
      assert.deepEqual(await send(payload,"bad"),[401,{error:"Unauthorized"}]);
      assert.deepEqual(await send(payload,token,gated),[404,{error:"Seasonal scanner unavailable"}]);
      for(const body of [null,{...payload,evidence:"unknown"},{...payload,aid:String(payload.aid)},{...payload,owner:" "}])
        assert.deepEqual(await send(body),[400,{error:"Invalid ban confirmation"}]);
      for(const mismatch of [{owner:"other"},{cycleId:"old-cycle"},{aid:9712},{runId:2},{taskId:2}])
        assert.deepEqual(await send({...payload,...mismatch}),[409,{error:"Ban confirmation failed"}]);
      db.exec("UPDATE scan_tasks SET kind='profile'");
      assert.deepEqual(await send(),[409,{error:"Ban confirmation failed"}]);
      db.prepare("UPDATE scan_tasks SET kind='ban_check',leased_until=?").run(now-1);
      assert.deepEqual(await send(),[409,{error:"Ban confirmation failed"}]);
      db.prepare("UPDATE scan_tasks SET leased_until=?").run(now+60_000);
      db.exec("CREATE TRIGGER simulated_ban_failure BEFORE UPDATE ON scan_members WHEN NEW.active=0 BEGIN SELECT RAISE(ABORT,'simulated ban rollback'); END");
      assert.deepEqual(await send(),[503,{error:"Ban confirmation failed"}]);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM upstream_ban_confirmations").get().n,0);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM player_profiles WHERE confirmed_banned=1").get().n,0);
      db.exec("DROP TRIGGER simulated_ban_failure");
      assert.deepEqual(await send(),[200,{ok:true}]);
      refOp();
      for(const sql of ["SELECT cycle_id,aid,confirmed_banned FROM player_profiles ORDER BY cycle_id",
        "SELECT cycle_id,aid,active FROM scan_members ORDER BY cycle_id",
        "SELECT cycle_id,aid,mode,source FROM upstream_ban_confirmations",
        "SELECT * FROM excluded_players"]){
        assert.deepEqual(db.prepare(sql).all(),reference.prepare(sql).all(),sql);
      }
      assert.deepEqual(await send(),[200,{ok:true}]);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM upstream_ban_confirmations").get().n,1);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM player_profiles").get().n,2);
    } finally{await gated.stop();await backend.stop();}
  }finally{db.close();reference.close();try { await rm(root,{recursive:true,force:true}); } catch { }}
});

test("native manual Seasonal run preserves claims, lease recovery and the five-error stop",async(t)=>{
  if(!process.env.RUST_BACKEND_BIN)return t.skip("full Rust backend required");
  const {mkdtemp,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {DatabaseSync}=await import("node:sqlite");
  const {createSqliteSeasonalStore,upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const {createSqliteSeasonalOperatorStore}=await import("../lib/seasonal/operator.ts");
  const {startRustBackend}=await import("./fixtures/rust-seasonal-http.mjs");
  const dir=await mkdtemp(join(tmpdir(),"native-seasonal-run-")),path=join(dir,"progression.db"),playerPath=join(dir,"players.db");
  const db=new DatabaseSync(path),players=new DatabaseSync(playerPath);
  createSqliteSeasonalStore(db);createSqliteSeasonalOperatorStore(db);
  const now=Date.now(), cycleId="native-run-fixture", owner="fixture-worker", token="synthetic run fixture auth token valid length";
  const cycle={mode:"seasonal",cycleId,startsAt:now-60_000,endsAt:now+86_400_000,enabled:true,upstreamContract:"direct_profile"};
  try{
    upsertSqliteSeasonCycle(db,cycle);
    players.exec("CREATE TABLE player_index(aid INTEGER PRIMARY KEY,nickname TEXT NOT NULL); CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
    const task=db.prepare("INSERT INTO scan_tasks(mode,cycle_id,aid,kind,priority,state,available_at,created_at,updated_at) VALUES('seasonal',?,?,?,1,'queued',?,?,?)");
    task.run(cycleId,7000,"linked_pvp",now,now,now);
    const env={PATH:"",NODE_ENV:"test",PROFILE_REFRESH_SECRET:token,PROGRESSION_SQLITE_PATH:path,SQLITE_PATH:playerPath,
       SEASONAL_CYCLE_ID:cycleId,SEASONAL_ENABLED:"true",SEASONAL_COLLECTION_SOURCE:"operator",
       SEASONAL_STARTS_AT:String(cycle.startsAt),SEASONAL_ENDS_AT:String(cycle.endsAt),SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
       SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json"};
    const backend=await startRustBackend(env);
    const jsonFeed=await startRustBackend({...env,SEASONAL_COLLECTION_SOURCE:"json_feed",SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"true",
      SEASONAL_PROFILE_UPDATED_URL:"https://players.tarkov.dev/pvp-season/updated.json",SEASONAL_PROFILE_INDEX_URL:"https://players.tarkov.dev/pvp-season/index.json"});
    try{
      const send=async(body,secret=token,app=backend)=>{
        const res=await fetch(app.base+"/api/operator/seasonal/run",{
          method:"POST",headers:{Authorization:"Bearer "+secret,"Content-Type":"application/json"},
          body:JSON.stringify(body),signal:AbortSignal.timeout(5000),
        });
        assert.equal(res.headers.get("cache-control"),"no-store");
        assert.equal(res.headers.get("referrer-policy"),"no-referrer");
        return [res.status,await res.json()];
      };
      const claim={action:"claim",cycleId,owner};
      assert.deepEqual(await send(claim,"bad token"),[401,{error:"Unauthorized"}]);
      assert.deepEqual(await send(claim,token,jsonFeed),[404,{error:"Seasonal JSON feed owns collection"}]);
      assert.deepEqual(await send(null),[400,{error:"Invalid JSON"}]);
      assert.deepEqual(await send({...claim,cycleId:"other"}),[409,{error:"Seasonal scanner unavailable"}]);
      const [code,first]=await send(claim);
      assert.equal(code,200);
      assert.equal(first.run.owner,owner);
      assert.equal(first.run.state,"running");
      assert.equal(first.task.aid,7000);
      assert.deepEqual(Object.keys(first.task).sort(),[
        "id","mode","cycleId","aid","kind","priority","state","previousProfileUpdatedAt","leaseOwner","leasedUntil","attempts","availableAt",
      ].sort());
      const [waitCode,wait]=await send(claim);
      assert.equal(waitCode,200);
      assert.equal(wait.task,null);
      assert.equal(wait.run.id,first.run.id);
      assert.equal(wait.retryAt,first.task.leasedUntil);
      db.prepare("UPDATE scan_tasks SET leased_until=? WHERE id=?").run(now-1,first.task.id);
      const action={action:"outcome",runId:first.run.id,taskId:first.task.id,owner,outcome:"completed"};
      assert.deepEqual(await send(action),[409,{error:"Active Seasonal lease not found"}]);
      const [,reclaimed]=await send(claim);
      assert.equal(reclaimed.task.id,first.task.id);
      assert.equal(reclaimed.task.attempts,2);
      assert.deepEqual(await send({...action,owner:"other-worker"}),[409,{error:"Active Seasonal lease not found"}]);
      assert.deepEqual(await send({...action,detail:"x".repeat(501)}),[400,{error:"outcome detail is too long"}]);
      assert.deepEqual(await send(action),[200,{stopped:false,exitCode:0,consecutiveErrors:0}]);
      assert.equal(db.prepare("SELECT state FROM scan_tasks WHERE aid=7000 AND kind='linked_pvp'").get().state,"completed");
      assert.equal(db.prepare("SELECT priority FROM scan_tasks WHERE aid=7000 AND kind='profile'").get().priority,4);
      for(let i=0;i<5;i++) task.run(cycleId,7010+i,"profile",now,now,now);
      for(let i=0;i<5;i++){
        const [,next]=await send(claim);
        assert.equal(next.run.id,first.run.id);
        assert.equal(next.task.aid,7010+i);
        assert.deepEqual(await send({...action,taskId:next.task.id,outcome:"upstream_error",detail:"synthetic"}),[
          200,{stopped:i===4,exitCode:i===4?1:0,consecutiveErrors:i+1},
        ]);
      }
      assert.equal(db.prepare("SELECT state FROM scan_runs WHERE id=?").get(first.run.id).state,"stopped");
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM scan_task_outcomes WHERE run_id=?").get(first.run.id).n,6);
      assert.deepEqual(await send(action),[409,{error:"Active Seasonal lease not found"}]);
      const [,fresh]=await send(claim);
      assert.notEqual(fresh.run.id,first.run.id);
      assert.equal(fresh.task.aid,7000);
    }finally{await jsonFeed.stop();await backend.stop();}
  }finally{db.close();players.close();try { await rm(dir,{recursive:true,force:true}); } catch { }}
});

test("native manual Seasonal capture fences both raw and linked PvP jobs",async(t)=>{
  if(!process.env.RUST_BACKEND_BIN||process.env.PVE_SYNC_HTTP_FIXTURE!=="1")return t.skip("debug backend and controlled HTTP fixture required");
  const {mkdtemp,readFile,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {DatabaseSync}=await import("node:sqlite");
  const {createServer}=await import("node:http");
  const {createSqliteSeasonalStore,upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const {startRustBackend}=await import("./fixtures/rust-seasonal-http.mjs");
  const root=await mkdtemp(join(tmpdir(),"native-manual-seasonal-capture-")),path=join(root,"progression.db"),playersPath=join(root,"players.db");
  const db=new DatabaseSync(path),players=new DatabaseSync(playersPath);
  const fixture=JSON.parse(await readFile(new URL("fixtures/seasonal-direct-profile.json",import.meta.url),"utf8"));
  const now=Date.now(), aid=fixture.aid,cycleId="manual-capture-fixture", owner="native-test-owner";
  const cycle={mode:"seasonal",cycleId,startsAt:fixture.updated-86_400_000,endsAt:now+86_400_000,
    enabled:true,upstreamContract:"direct_profile"};
  const regular={aid,updated:now-2000,info:{nickname:"regular source",side:"Usec",experience:12000},
    pmcStats:{eft:{totalInGameTime:432_000,overAllCounters:{Items:[{Key:["Sessions","Pmc"],Value:10}]}}},
    skills:{Common:[]},achievements:{joined:now-10}};
  const requests=[];
  let routeState="missing";
  const source=createServer((req,res)=>{
    requests.push([new URL(req.url,"http://127.0.0.1").pathname,req.headers.authorization??null]);
    if(routeState==="missing"){res.writeHead(404).end();return;}
    if(routeState==="wrong"){res.end(JSON.stringify({...regular,aid:aid+8}));return;}
    if(routeState==="steal"){
      db.exec("UPDATE scan_tasks SET lease_owner='other' WHERE id=2");
      res.end(JSON.stringify({...regular,updated:regular.updated+1_000}));
      return;
    }
    res.end(JSON.stringify(regular));
  });
  try{
    createSqliteSeasonalStore(db);
    upsertSqliteSeasonCycle(db,cycle);
    const schema=(await readFile(new URL("../lib/db.ts",import.meta.url),"utf8")).match(/CREATE TABLE IF NOT EXISTS players [(][\s\S]*?\n[)];/)?.[0];
    assert.ok(schema,"current production players schema must exist");
    players.exec(schema+" CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE TABLE regular_risk_achievement_owners(aid INTEGER,ach_id TEXT,hours REAL,PRIMARY KEY(aid,ach_id));");
    db.prepare("INSERT INTO scan_runs(id,mode,cycle_id,owner,state,started_at,updated_at) VALUES(1,'seasonal',?,?,'running',?,?)").run(cycleId,owner,now,now);
    const task=db.prepare("INSERT INTO scan_tasks(id,mode,cycle_id,aid,kind,priority,state,lease_owner,leased_until,available_at,created_at,updated_at) VALUES(?,'seasonal',?,?,?,1,'leased',?,?,?,?,?)");
    task.run(1,cycleId,aid,"profile",owner,now+50_000,now,now,now);
    task.run(2,cycleId,aid,"linked_pvp",owner,now+50_000,now,now,now);
    await new Promise(resolve=>source.listen(0,"127.0.0.1",resolve));
    const token="synthetic manual capture token longer than 32";
    const env={PATH:"",NODE_ENV:"test",PROFILE_REFRESH_SECRET:token,PROGRESSION_SQLITE_PATH:path,SQLITE_PATH:playersPath,
      RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+source.address().port,
      SEASONAL_CYCLE_ID:cycleId,SEASONAL_ENABLED:"true",SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
      SEASONAL_STARTS_AT:String(cycle.startsAt),SEASONAL_ENDS_AT:String(cycle.endsAt),
      SEASONAL_COLLECTION_SOURCE:"operator",SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json"};
    const backend=await startRustBackend(env);
    const jsonCollector=await startRustBackend({...env,SEASONAL_COLLECTION_SOURCE:"json_feed",SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"true",
      SEASONAL_PROFILE_UPDATED_URL:"https://players.tarkov.dev/pvp-season/updated.json",SEASONAL_PROFILE_INDEX_URL:"https://players.tarkov.dev/pvp-season/index.json"});
    try{
      const query={aid,cycleId,owner,runId:1,taskId:1,profile:fixture};
      const linked={...query,taskId:2};
      const send=async(body,secret=token,server=backend)=>{
        const res=await fetch(server.base+"/api/operator/seasonal/profile",{
          method:"POST",body:JSON.stringify(body),headers:{Authorization:"Bearer "+secret,"Content-Type":"application/json"},
          signal:AbortSignal.timeout(5000),
        });
        assert.equal(res.headers.get("cache-control"),"no-store");
        assert.equal(res.headers.get("referrer-policy"),"no-referrer");
        return [res.status,await res.json()];
      };
      assert.deepEqual(await send(query,"invalid"),[401,{error:"Unauthorized"}]);
      assert.deepEqual(await send(query,token,jsonCollector),[404,{error:"Seasonal JSON feed owns collection"}]);
      assert.deepEqual(await send({...query,cycleId:"other"}),[400,{error:"Invalid Seasonal capture"}]);
      assert.deepEqual(await send({...query,owner:"other"}),[409,{error:"Active Seasonal lease not found"}]);
      assert.deepEqual(await send({...query,profile:{...fixture,aid:aid+1}}),[409,{error:"Invalid Seasonal profile"}]);
      assert.deepEqual(await send(query),[200,{state:"baseline"}]);
      assert.deepEqual(await send(query),[200,{state:"duplicate"}]);
      assert.deepEqual(requests,[]);
      assert.deepEqual(await send(linked),[409,{error:"PvP profile is not cached yet"}]);
      routeState="wrong";
      assert.deepEqual(await send(linked),[409,{error:"PvP profile account mismatch"}]);
      routeState="good";
      assert.deepEqual(await send(linked),[200,{state:"linked_pvp"}]);
      assert.equal(players.prepare("SELECT profile_updated_at FROM players WHERE aid=?").get(aid).profile_updated_at,regular.updated);
      const row=db.prepare("SELECT lifetime_pvp_hours,linked_pvp_achievements,linked_pvp_profile_updated_at FROM player_profiles WHERE aid=?").get(aid);
      assert.equal(row.lifetime_pvp_hours,120);
      assert.deepEqual(JSON.parse(row.linked_pvp_achievements),["joined"]);
      assert.equal(row.linked_pvp_profile_updated_at,regular.updated);
      const count=db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE mode='seasonal'").get().n;
      assert.equal(count,1);
      routeState="steal";
      assert.deepEqual(await send(linked),[409,{error:"Active Seasonal lease not found"}]);
      assert.equal(players.prepare("SELECT profile_updated_at FROM players WHERE aid=?").get(aid).profile_updated_at,regular.updated);
      assert.equal(db.prepare("SELECT linked_pvp_profile_updated_at FROM player_profiles WHERE aid=?").get(aid).linked_pvp_profile_updated_at,regular.updated);
      assert.ok(requests.every(([path,header])=>path==="/profile/"+aid+".json"&&header===null));
    }finally{await jsonCollector.stop();await backend.stop();}
  }finally{
    source.closeAllConnections();source.close();db.close();players.close();
    try { await rm(root,{recursive:true,force:true}); } catch { }
  }
});

test("native Seasonal targeted refresh settles its candidate in the same transaction as capture",async(t)=>{
  if(!process.env.RUST_BACKEND_BIN||process.env.PVE_SYNC_HTTP_FIXTURE!=="1")return t.skip("debug backend and controlled HTTP fixture required");
  const {mkdtemp,readFile,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {DatabaseSync}=await import("node:sqlite");
  const {createServer}=await import("node:http");
  const {createSqliteSeasonalStore,upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const {startRustBackend}=await import("./fixtures/rust-seasonal-http.mjs");
  const dir=await mkdtemp(join(tmpdir(),"native-seasonal-targeted-refresh-"));
  const path=join(dir,"progression.db"),playersPath=join(dir,"players.db"),avgPath=join(dir,"averages.db");
  const db=new DatabaseSync(path),players=new DatabaseSync(playersPath),avg=new DatabaseSync(avgPath);
  createSqliteSeasonalStore(db);
  const sample=JSON.parse(await readFile(new URL("fixtures/seasonal-direct-profile.json",import.meta.url),"utf8"));
  const now=Date.now(),cycleId="targeted-refresh-fixture",owner="fixture-worker";
  const cycle={mode:"seasonal",cycleId,startsAt:sample.updated-86_400_000,endsAt:now+86_400_000,enabled:true,upstreamContract:"direct_profile"};
  const calls=[];
  let behavior="fresh";
  const source=createServer((req,res)=>{
    const url=new URL(req.url,"http://127.0.0.1");
    const aid=Number(/\/(\d+)\.json$/.exec(url.pathname)?.[1]);
    calls.push([aid,req.headers.authorization??null,url.searchParams.getAll("v").length]);
    if(behavior==="503"){res.writeHead(503).end();return;}
    if(behavior==="404"){res.writeHead(404).end();return;}
    if(behavior==="invalid"){res.end("{");return;}
    if(behavior==="steal")db.prepare("UPDATE seasonal_progression_refresh_candidates SET lease_owner='other' WHERE aid=?").run(aid);
    res.end(JSON.stringify({...sample,aid}));
  });
  try{
    upsertSqliteSeasonCycle(db,cycle);
    players.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);");
    avg.exec("CREATE TABLE average_publication_state(scope TEXT PRIMARY KEY,dirty_at INTEGER)");
    await new Promise(resolve=>source.listen(0,"127.0.0.1",resolve));
    const token="synthetic refresh bearer token with valid length";
    const env={PATH:"",NODE_ENV:"test",PROFILE_REFRESH_SECRET:token,PROGRESSION_SQLITE_PATH:path,SQLITE_PATH:playersPath,
      AVERAGE_PUBLICATIONS_ENABLED:"true",AVERAGE_PUBLICATION_SQLITE_PATH:avgPath,RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+source.address().port,
      SEASONAL_CYCLE_ID:cycleId,SEASONAL_ENABLED:"true",SEASONAL_COLLECTION_SOURCE:"operator",
      SEASONAL_STARTS_AT:String(cycle.startsAt),SEASONAL_ENDS_AT:String(cycle.endsAt),
      SEASONAL_UPSTREAM_CONTRACT:"direct_profile",SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json"};
    const backend=await startRustBackend(env);
    try{
      const send=async(body,secret=token)=>{
        const response=await fetch(backend.base+"/api/operator/seasonal/refresh",{
          method:"POST",body:JSON.stringify(body),headers:{Authorization:"Bearer "+secret,"Content-Type":"application/json"},
          signal:AbortSignal.timeout(5000),
        });
        assert.equal(response.headers.get("cache-control"),"no-store");
        assert.equal(response.headers.get("referrer-policy"),"no-referrer");
        return [response.status,await response.json()];
      };
      const restart=async(aids)=>{
        const [status,body]=await send({action:"restart",owner,cycleId,candidates:aids.map((aid,i)=>({aid,updatedAt:i+1}))});
        assert.equal(status,200);assert.equal(body.received,aids.length);assert.equal(body.accepted,aids.length);
      };
      const claim=async()=>{
        const [status,body]=await send({action:"claim",owner,cycleId});
        assert.equal(status,200);
        return {action:"capture",runId:body.run.id,candidateId:body.candidate.id,aid:body.candidate.aid,owner,cycleId};
      };
      const progress=(input)=>db.prepare("SELECT state,outcome FROM seasonal_progression_refresh_candidates WHERE id=?").get(input.candidateId);
      const snapshots=(aid)=>db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE mode='seasonal' AND aid=?").get(aid).n;
      assert.deepEqual(await send({action:"claim",owner},"bad"),[401,{error:"Unauthorized"}]);
      assert.deepEqual(await send(null),[400,{error:"Invalid JSON"}]);
      assert.deepEqual(await send({action:"claim",owner,cycleId:"retired"}),[409,{error:"Seasonal cycle changed"}]);
      assert.deepEqual(await send({action:"restart",owner,candidates:[]}),[400,{error:"Seasonal refresh candidate list is empty"}]);
      await restart([701]);
      let input=await claim();
      assert.deepEqual(await send({...input,owner:"other"}),[409,{error:"Active Seasonal refresh lease not found"}]);
      assert.deepEqual(calls,[]);
      db.exec("CREATE TRIGGER fail_refresh_completion BEFORE UPDATE ON seasonal_progression_refresh_candidates WHEN NEW.state='completed' BEGIN SELECT RAISE(ABORT,'simulated completion failure'); END");
      assert.deepEqual(await send(input),[503,{error:"Seasonal profile storage unavailable"}]);
      assert.equal(snapshots(701),0);
      assert.equal(progress(input).state,"leased");
      assert.equal(avg.prepare("SELECT COUNT(*) AS n FROM average_publication_state").get().n,0);
      db.exec("DROP TRIGGER fail_refresh_completion");
      assert.deepEqual(await send(input),[200,{state:"updated",profileUpdatedAt:sample.updated,capture:{inserted:true,status:"baseline"}}]);
      assert.equal(snapshots(701),1);
      assert.equal(progress(input).outcome,"completed");
      assert.ok(avg.prepare("SELECT dirty_at FROM average_publication_state WHERE scope=?").get("seasonal:"+cycleId).dirty_at>=now);
      behavior="503";
      await restart([701]);
      input=await claim();
      assert.deepEqual(await send(input),[200,{state:"stored",profileUpdatedAt:sample.updated,capture:{inserted:false,status:"stored"}}]);
      assert.equal(snapshots(701),1);
      assert.equal(progress(input).outcome,"completed");
      behavior="404";
      await restart([702]);
      input=await claim();
      assert.deepEqual(await send(input),[200,{state:"not_found",capture:{inserted:false,status:"not_found"}}]);
      assert.equal(progress(input).outcome,"not_found");
      behavior="invalid";
      await restart([703]);
      input=await claim();
      assert.deepEqual(await send(input),[502,{error:"Invalid Seasonal profile payload"}]);
      assert.equal(progress(input).state,"leased");
      assert.deepEqual(await send({...input,action:"release"}),[200,{released:true}]);
      input=await claim();
      assert.deepEqual(await send({...input,action:"skip",outcome:"skipped"}),[200,{state:"skipped"}]);
      assert.equal(progress(input).outcome,"skipped");
      behavior="steal";
      await restart([704]);
      input=await claim();
      assert.deepEqual(await send(input),[409,{error:"Active Seasonal refresh lease not found"}]);
      assert.equal(progress(input).state,"leased");
      assert.equal(snapshots(704),0);
      assert.ok(calls.every(([,token,keys])=>token===null&&keys===1));
    }finally{await backend.stop();}
  }finally{
    source.closeAllConnections();source.close();db.close();players.close();avg.close();
    try { await rm(dir,{recursive:true,force:true}); } catch { }
  }
});
