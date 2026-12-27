import assert from "node:assert/strict";
import { execFile, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { tmpdir } from "node:os";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { rustCohortBinary, syntheticCohortRows } from "./fixtures/rust-cohort-data.mjs";
import { ARENA_TEST_MODES, syntheticArenaRows } from "./fixtures/rust-arena-seasonal-data.mjs";
import { createSeasonalPopulationFixture, seasonalPopulationRows, SEASONAL_TEST_CYCLE } from "./fixtures/rust-seasonal-population-data.mjs";
import { rustBackendBinary, startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const session=(scope,source,out,worker,settings=[],extra={})=>exec(rustBackendBinary(),[
  "refresh-average-publication",scope,source,out,worker,...settings,
],{env:{PATH:"",SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:SEASONAL_TEST_CYCLE,SEASONAL_STARTS_AT:"2020-01-01",
  SEASONAL_UPSTREAM_CONTRACT:"direct_profile",...extra},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
const read=(db,scope)=>db.prepare("SELECT p.variant,p.payload_json FROM average_publication_payloads p"+
  " JOIN average_publication_current c USING(scope,generation) WHERE p.scope=? ORDER BY p.variant").all(scope);
const jobFor=(scope,startedAt)=>scope==="arena"
  ?{kind:"arena_publication",mode:"arena",args:[]}:scope.startsWith("seasonal:")
    ?{kind:"seasonal_publication",mode:"seasonal",args:[scope.slice(9),startedAt]}
    :{kind:"persistent_publication",mode:scope,args:[36,startedAt]};

test("offline native average refresh runs the actual Rust worker for all four SQLite scopes", {timeout:45_000},async t=>{
  const worker=rustCohortBinary();
  assert.ok(existsSync(worker),`build the Rust cohort worker before this test: ${worker}`);
  const previous={SQLITE_PATH:process.env.SQLITE_PATH,PROGRESSION_SQLITE_PATH:process.env.PROGRESSION_SQLITE_PATH};
  let f,out;
  try{
    f=await createSeasonalPopulationFixture("native-average-refresh-");
    const players=process.env.SQLITE_PATH,progression=process.env.PROGRESSION_SQLITE_PATH;
    const path=join(f.directory,"native.db");
    out=new DatabaseSync(path);
    const now=Date.now();
    f.seed(seasonalPopulationRows(61,now),now);
    for(const mode of ["regular","pve"])f.seedPlayers(syntheticCohortRows(61),now,mode);
    for(const mode of ARENA_TEST_MODES)f.seedArena(syntheticArenaRows(61,{arenaMode:mode}));
    for(const scope of ["regular","pve","seasonal:"+SEASONAL_TEST_CYCLE,"arena"]){
      const mode=scope.startsWith("seasonal:")?"seasonal":scope;
      const result=await session(scope,mode==="seasonal"?progression:players,path,worker);
      assert.equal(result.variants,scope==="arena"?10:4);
      const state=out.prepare("SELECT last_started_at,last_error FROM average_publication_state WHERE scope=?").get(scope);
      assert.equal(state.last_error,null);
      const raw=spawnSync(worker,[],{input:JSON.stringify({id:1,version:1,args:[jobFor(scope,state.last_started_at)]})+"\n",
        env:{PATH:"",SQLITE_PATH:players,PROGRESSION_SQLITE_PATH:progression},encoding:"utf8",timeout:15_000});
      assert.equal(raw.status,0,raw.stderr);
      const reply=JSON.parse(raw.stdout);assert.equal(reply.error,undefined);
      const expected=mode==="seasonal"?reply.result.payloads:reply.result;
      assert.deepEqual(Object.fromEntries(read(out,scope).map(row=>[row.variant,JSON.parse(row.payload_json)])),expected);
    }
    const before=read(out,"arena");
    await assert.rejects(session("arena",players,path,join(f.directory,"missing-worker")),/existing worker and source/);
    assert.deepEqual(read(out,"arena"),before);
    assert.equal(out.prepare("SELECT last_error FROM average_publication_state WHERE scope='arena'").get().last_error,"native average worker failed");
    await assert.rejects(session("seasonal:other-cycle",progression,path,worker),/inactive Seasonal/);
    await assert.rejects(session("arena",players,players,worker),/distinct existing/);
    await session("arena",players,path,worker);
    assert.equal(out.prepare("SELECT last_error FROM average_publication_state WHERE scope='arena'").get().last_error,null);
    const cycle=(executable=worker,env={})=>exec(rustBackendBinary(),[
      "materialize-average-due",players,progression,path,executable,
    ],{env:{PATH:"",SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:SEASONAL_TEST_CYCLE,SEASONAL_STARTS_AT:"2020-01-01",
      SEASONAL_UPSTREAM_CONTRACT:"direct_profile",...env},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
    const missing=join(f.directory,"missing-worker");
    assert.ok((await cycle(missing)).scopes.every(s=>s.status==="skipped"));
    f.playersDb.exec("CREATE TABLE IF NOT EXISTS arena_profile_sync_lease(id INTEGER PRIMARY KEY,owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL);");
    f.playersDb.prepare("INSERT INTO arena_profile_sync_lease VALUES(1,'fixture',?)").run(Date.now());
    await assert.rejects(cycle(),err=>err.code===75&&JSON.parse(err.stdout).deferred===true);
    f.playersDb.prepare("UPDATE arena_profile_sync_lease SET heartbeat_at=?").run(Date.now()-31*60_000);
    out.prepare("UPDATE average_publication_current SET generated_at=? WHERE scope='regular'").run(Date.now()-7*60*60_000);
    out.prepare("UPDATE average_publication_state SET dirty_at=?,last_completed_at=? WHERE scope='pve'")
      .run(Date.now()-6*60_000,Date.now()-20*60_000);
    const processed=await cycle();
    assert.deepEqual(processed.scopes.map(item=>[item.scope,item.status]),
      [["regular","published"],["pve","published"],["arena","skipped"],["seasonal:"+SEASONAL_TEST_CYCLE,"skipped"]]);
    out.prepare("UPDATE average_publication_current SET generated_at=? WHERE scope='regular'").run(Date.now()-7*60*60_000);
    const preserved=read(out,"regular");
    await assert.rejects(cycle(missing),err=>err.code===1&&JSON.parse(err.stdout).scopes[0].status==="failed");
    assert.deepEqual(read(out,"regular"),preserved);
    await assert.rejects(cycle(worker,{SEASONAL_UPSTREAM_CONTRACT:"invalid"}),/invalid cycle configuration/);
    await t.test("only the active season is published and served; archive and last valid result survive failure",
      async t=>checkSeasonalRefresh(f,t));

  }finally{
    try { try { out?.close(); } finally { await f?.cleanup(); } } finally {
      for(const [key,value] of Object.entries(previous)){
        if(value===undefined)delete process.env[key];else process.env[key]=value;
      }
    }
  }
});

test("offline native average worker timeout or malformed response never writes payloads", {skip:process.platform==="win32"},async(t)=>{
  const directory=mkdtempSync(join(tmpdir(),"native-average-errors-"));
  t.after(() => removeClosedFixture(t, directory));
  const path=join(directory,"publication.db"),source=join(directory,"source.db");
  let out,input;
  try{
    out=new DatabaseSync(path);
    input=new DatabaseSync(source);
    const slow=join(directory,"slow-worker"),wrong=join(directory,"wrong-worker");
    writeFileSync(slow,"#!/bin/sh\nexec /bin/sleep 3\n",{mode:0o700});
    writeFileSync(wrong,"#!/bin/sh\nIFS= read -r request || exit 1\nprintf '%s\\n' '{\"id\":2,\"result\":{}}'\n",{mode:0o700});
    await assert.rejects(session("regular",source,path,slow,["100"]),/worker timed out/);
    await assert.rejects(session("regular",source,path,wrong),/did not produce the requested scope/);
    assert.equal(out.prepare("SELECT COUNT(*) AS n FROM average_publication_payloads").get().n,0);
    assert.equal(out.prepare("SELECT COUNT(*) AS n FROM average_publication_current").get().n,0);
  }finally{
    try { input?.close(); } finally { out?.close(); }
  }
});

async function checkSeasonalRefresh(f,t){
  const active="untar-control-s2", archive="kord-breach-s1";
  const source=process.env.PROGRESSION_SQLITE_PATH, path=join(f.directory,"untar-averages.db");
  const db=new DatabaseSync(path), worker=rustCohortBinary();
  let web;
  t.after(async()=>{try{await web?.stop();}finally{db.close();}});
  const now=Date.now(), day=86_400_000;
  const refresh=(cycle,extra={},bin=worker)=>session("seasonal:"+cycle,source,path,bin,[],{SEASONAL_CYCLE_ID:cycle,...extra});
  // Publish a real older season first. Its source rows deliberately reuse AIDs and have extreme counters.
  f.seed([{aid:1,cycle_id:archive,lifetime_pvp_hours:90000,snapshot:{deaths:1,total_kills:50000}}],now);
  f.seasonalDb.prepare("UPDATE season_cycles SET starts_at=? WHERE cycle_id=?").run(now-200*day,archive);
  const old=await refresh(archive);
  function saved(cycle){
    const scope="seasonal:"+cycle;
    return Object.fromEntries(["current","state","payloads"].map(name=>[name,db.prepare(
      "SELECT * FROM average_publication_"+name+" WHERE scope=?"+(name==="payloads"?" ORDER BY generation,variant":""),
    ).all(scope)]));
  }
  const archiveBefore=saved(archive);
  const url=cycle=>"/api/seasonal/average?cycle="+cycle;
  f.seed([{aid:1,cycle_id:active,lifetime_pvp_hours:10,profile_updated_at:now-day,snapshot:{deaths:2,total_kills:8}},
    {aid:2,cycle_id:active,lifetime_pvp_hours:null,profile_updated_at:now-91*day,snapshot:{deaths:0,total_kills:0}}],now);
  f.seasonalDb.prepare("UPDATE season_cycles SET starts_at=? WHERE mode='seasonal' AND cycle_id=?").run(now-150*day,active);
  const env={SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:active,SEASONAL_STARTS_AT:String(now-150*day),
    SEASONAL_UPSTREAM_CONTRACT:"direct_profile", SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json",
    AVERAGE_PUBLICATION_SQLITE_PATH:path,AVERAGE_PUBLICATIONS_ENABLED:"true",RUST_COHORT_BIN:worker};
  web=await startRustBackend(env);
  const get=async q=>{const r=await fetch(web.base+q,{signal:AbortSignal.timeout(6000)});return [r,await r.json()];};
  const check=(cycle=active,file=path)=>session("seasonal:"+cycle,join(f.directory,"unused-source"),file,
    join(f.directory,"unused-worker"),["--check-current"],{SEASONAL_CYCLE_ID:cycle});
  assert.deepEqual(await check(),{valid:false});
  assert.deepEqual(await check(active,join(f.directory,"absent-current.db")),{valid:false});
  assert.equal(existsSync(join(f.directory,"absent-current.db")),false);
  assert.equal((await get(url(active)))[0].status,503);
  const before=Date.now(), published=await refresh(active), after=Date.now();
  assert.ok(published.generatedAt>=before && published.generatedAt<=after);
  assert.equal(published.variants,4);
  for(const period of ["all","90d"])for(const statistic of ["median","trimmed_mean"]){
    const [r,body]=await get(url(active)+"&statistic="+statistic+"&period="+period);
    assert.equal(r.status,200);assert.equal(r.headers.get("x-average-source"),"publication");
    assert.equal(r.headers.get("x-average-generation"),String(published.generation));
    assert.equal(r.headers.get("x-average-generated-at"),String(published.generatedAt));
    assert.equal(body.cycleId,active);assert.equal(body.statistic,statistic);assert.equal(body.period,period);
    assert.equal(body.total,period==="all"?2:1);assert.equal(body.averages.kd_ratio,period==="all"?2:4);
    assert.equal(body.metricCounts.hours,1);assert.equal(body.buckets.reduce((n,b)=>n+b.n,0),1);
  }
  const [archived,archBody]=await get(url(archive));
  assert.equal(archived.status,200);assert.equal(archived.headers.get("x-average-generation"),String(old.generation));
  assert.equal(archBody.cycleId,archive);assert.equal(archBody.averages.kd_ratio,50000);
  const activeBefore=saved(active);
  assert.deepEqual(await check(),{valid:true,...published});
  assert.deepEqual(await check(archive),{valid:true,...old});
  const variant=activeBefore.payloads.find(row=>row.generation===published.generation&&row.variant==="standard:trimmed_mean:all");
  const changePayload=(payload,at=variant.generated_at)=>db.prepare("UPDATE average_publication_payloads SET payload_json=?,generated_at=? WHERE scope=? AND generation=? AND variant=?").run(payload,at,variant.scope,variant.generation,variant.variant);
  try{
    const malformed=JSON.parse(variant.payload_json);
    delete malformed.metricCounts;
    changePayload(JSON.stringify(malformed));
    assert.deepEqual(await check(),{valid:false});
    assert.equal((await get(url(active)))[0].status,503);
    changePayload("{truncated");
    assert.deepEqual(await check(),{valid:false});
    changePayload(variant.payload_json,variant.generated_at+1);
    assert.deepEqual(await check(),{valid:false});
  }finally{changePayload(variant.payload_json);}
  db.prepare("DELETE FROM average_publication_payloads WHERE scope=? AND generation=? AND variant=?").run(variant.scope,variant.generation,variant.variant);
  try{assert.deepEqual(await check(),{valid:false});}
  finally{db.prepare("INSERT INTO average_publication_payloads(scope,generation,variant,generated_at,payload_json) VALUES(?,?,?,?,?)").run(
    variant.scope,variant.generation,variant.variant,variant.generated_at,variant.payload_json);}
  assert.deepEqual(await check(),{valid:true,...published});
  assert.deepEqual(saved(active),activeBefore,"read-only verification preserves current and state");
  const tied="same-start";
  f.seasonalDb.prepare("INSERT INTO season_cycles(mode,cycle_id,starts_at,enabled,upstream_contract) VALUES('seasonal',?,?,1,'direct_profile')").run(tied,now-150*day);
  try{
    await assert.rejects(refresh(active),/inactive Seasonal/);
    await assert.rejects(refresh(tied),/inactive Seasonal/);
  }finally{f.seasonalDb.prepare("DELETE FROM season_cycles WHERE mode='seasonal' AND cycle_id=?").run(tied);}
  f.seasonalDb.prepare("UPDATE season_cycles SET ends_at=? WHERE cycle_id=?").run(Date.now(),active);
  try{await assert.rejects(refresh(active),/inactive Seasonal/);}
  finally{f.seasonalDb.prepare("UPDATE season_cycles SET ends_at=NULL WHERE cycle_id=?").run(active);}
  for(const extra of [{SEASONAL_ENDS_AT:String(now-1)}, {SEASONAL_STARTS_AT:String(now+day)}]){
    await assert.rejects(refresh(active,extra),/inactive Seasonal/);
  }
  // An old .env can still identify the superseded open-ended cycle; no failure marker may touch it.
  await assert.rejects(refresh(archive),/inactive Seasonal/);
  await assert.rejects(refresh("not-registered"),/inactive Seasonal/);
  assert.deepEqual(saved("not-registered"),{current:[],state:[],payloads:[]});
  assert.deepEqual(saved(archive),archiveBefore);assert.deepEqual(saved(active),activeBefore);
  if(process.platform!=="win32"){
    // The real worker finishes while destination writer lock is held. Disable
    // the source before that lock is released; both publication and failure
    // marker must then refuse to modify the now-closed cycle.
    const marker=join(f.directory,"worker-done"),wrapper=join(f.directory,"worker-wrapper");
    const quote=s=>"'"+s.replaceAll("'","'\\''")+"'";
    writeFileSync(wrapper,"#!/bin/sh\n"+quote(worker)+" \"$@\" || exit $?\nprintf done > "+quote(marker)+"\n",{mode:0o700});
    db.exec("BEGIN IMMEDIATE");
    let outstanding;
    try{
      let settled=false;
      outstanding=refresh(active,{},wrapper).then(value=>{settled=true;return {value};},error=>{settled=true;return {error};});
      const deadline=Date.now()+4000;
      while(!existsSync(marker)&&!settled&&Date.now()<deadline)await delay(15);
      assert.equal(existsSync(marker),true,"worker must complete before we mutate the registered season");
      // Give the backend time to reach the blocked write transaction.
      await delay(350);
      assert.equal(settled,false,"writer still waits for the destination lock");
      f.seasonalDb.prepare("UPDATE season_cycles SET enabled=0 WHERE cycle_id=?").run(active);
    }finally{db.exec("ROLLBACK");}
    try{
      const result=await outstanding;
      assert.match(result.error?.message??"",/inactive Seasonal/);
      assert.deepEqual(saved(active),activeBefore,"no payload, pointer or failure-state write after disabling source");
      assert.deepEqual(saved(archive),archiveBefore);
    }finally{f.seasonalDb.prepare("UPDATE season_cycles SET enabled=1 WHERE cycle_id=?").run(active);}
    // No transaction is left holding either database.
    f.seasonalDb.exec("BEGIN IMMEDIATE; ROLLBACK;");
    db.exec("BEGIN IMMEDIATE; ROLLBACK;");
    const busyStart=Date.now();
    f.seasonalDb.exec("BEGIN IMMEDIATE");
    try{await assert.rejects(refresh(active),/database is locked/);}
    finally{f.seasonalDb.exec("ROLLBACK");}
    assert.ok(Date.now()-busyStart<3000,"source lock attempt must be bounded and not hang under reversed order");
    assert.deepEqual(saved(active),activeBefore,"source lock contention must preserve publication");
    db.exec("BEGIN IMMEDIATE; ROLLBACK;");
    // In rollback-journal mode a genuine exclusive SQLite lock blocks the
    // read-only validation; an error must not be interpreted as invalid data.
    const lockedPath=join(f.directory,"locked-check.db"),locked=new DatabaseSync(lockedPath);
    try{
      locked.exec("CREATE TABLE hold(n); BEGIN EXCLUSIVE;");
      await assert.rejects(check(active,lockedPath),/database is locked/);
    }finally{locked.exec("ROLLBACK");locked.close();}
  }
  await assert.rejects(refresh(active,{},join(f.directory,"missing-worker")),/existing worker and source/);
  const [stale,staleBody]=await get(url(active));
  assert.equal(stale.status,200);assert.equal(stale.headers.get("x-average-stale"),"1");
  assert.equal(stale.headers.get("x-average-generation"),String(published.generation));assert.equal(staleBody.total,2);
  assert.deepEqual(saved(active).payloads,activeBefore.payloads);assert.deepEqual(saved(archive),archiveBefore);
}
