import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { rustBackendBinary, startRustBackend } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

registerHooks({resolve(specifier,context,nextResolve) {
  if(specifier==="server-only")return {shortCircuit:true,url:"data:text/javascript,export%20{}"};
  if(specifier.startsWith("@/"))return {shortCircuit:true,url:pathToFileURL(resolve(specifier.slice(2)+".ts")).href};
  try {return nextResolve(specifier,context);}
  catch(error) {
    if(specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier))return nextResolve(specifier+".ts",context);
    throw error;
  }
}});

test("Axum provides the old Seasonal three-kind contract with full rollout, cache and exact details", {timeout:45_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-seasonal-legacy-http-"));
  const apps=[];
  let db;
  t.after(async()=>{
    const stopped=await Promise.allSettled(apps.map(app=>app.stop()));
    db?.close();
    const failure=stopped.find(result=>result.status==="rejected");
    if(failure)throw failure.reason;
    removeClosedFixture(t,dir);
  });
  function file(name){return join(dir,name+".db");}
  const cycleId="synthetic-winter",mode="seasonal",day=86_400_000;
  const start=Date.UTC(2026,1,1);
  const vars={PROGRESSION_SQLITE_PATH:file("progression"),SEASONAL_CYCLE_ID:cycleId,SEASONAL_ENABLED:"true",
    SEASONAL_STARTS_AT:new Date(start).toISOString(),SEASONAL_COLLECTION_SOURCE:"operator",SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json",SEASONAL_ENDS_AT:"",
    AVERAGE_PUBLICATIONS_ENABLED:"true",AVERAGE_PUBLICATION_SQLITE_PATH:file("response-cache"),SQLITE_PATH:file("players"),ADMIN_ANALYTICS_SQLITE_PATH:file("admin")};
  for(const [key,value] of Object.entries(vars)){
    const previous=process.env[key];process.env[key]=value;
    t.after(()=>{if(previous===undefined)delete process.env[key];else process.env[key]=previous;});
  }
  if(process.platform==="linux"){
    const exec=promisify(execFile);
    const {stdout:migrated}=await exec(rustBackendBinary(),
      ["init-seasonal-schema","--synthetic-export-migrated-sqlite"],
      {env:{PATH:""},timeout:10_000,encoding:"buffer",maxBuffer:2*1024*1024});
    assert.ok(migrated.subarray(0,16).equals(Buffer.from("SQLite format 3\0")));
    writeFileSync(file("progression"),migrated,{flag:"wx",mode:0o600});
    db=new DatabaseSync(file("progression"));
    assert.deepEqual(db.prepare("SELECT id,prestige FROM progression_snapshots WHERE cycle_id='fixture' AND mode='seasonal' ORDER BY id").all()
      .map(({id,prestige})=>[id,prestige]),[[3,null],[9,null]]);
    assert.equal(db.prepare("SELECT seq FROM sqlite_sequence WHERE name='progression_snapshots'").get().seq,300);
  }else{
    db=new DatabaseSync(file("progression"));
    const {initializeSeasonalSchema}=await import("../lib/seasonal/storage.ts");
    initializeSeasonalSchema(db);
  }
  const {getProgressionBundleQuery}=await import("../lib/seasonal/progression-db.ts");
  db.prepare("INSERT INTO season_cycles(mode,cycle_id,starts_at,enabled) VALUES(?,?,?,1)").run(mode,cycleId,start);
  const profile=db.prepare("INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)");
  const snapshot=db.prepare("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,series_id,level,experience,pmc_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,stats_json) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)");
  const interval=db.prepare("INSERT INTO progression_intervals(mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,tempo_score,form_score,score_sample_n,confidence) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)");
  db.exec("BEGIN IMMEDIATE");
  for(let aid=1;aid<=209;aid++){
    profile.run(mode,cycleId,aid,"Synthetic "+aid,start+3*day,start+3*day,1000+aid%60,50000,160,20,90,70,308,100,start,start+3*day);
    let lastId,lastRaid,lastXp;
    for(const [index,raid] of [5,11,26,52].entries()){
      const at=start+index*day+aid%4,date=new Date(at).toISOString().slice(0,10),xp=aid+raid*125;
      const stats=JSON.stringify({pmcKilledPmc:index*4,pmcKdRatio:1.6,pvpStatsKnown:true});
      const id=Number(snapshot.run(mode,cycleId,aid,at,at,at,date,1,8+index,xp,raid,2+index,4+index,5+index,3+index,stats).lastInsertRowid);
      if(lastId)interval.run(mode,cycleId,aid,lastId,id,at,date,1,"valid",xp-lastXp,raid-lastRaid,0,1,1,5,1,
        20+aid%50+index/4,40+aid%45+index/3,10+aid%40,0.5+(aid%9)/20);
      lastId=id;lastRaid=raid;lastXp=xp;
    }
  }
  db.exec("COMMIT");
  const actualBundle=await getProgressionBundleQuery();
  assert.ok(actualBundle);
  const expected=await actualBundle({mode,cycleId,aid:1});
  async function app(overrides={}){
    const instance=await startRustBackend({...vars,PATH:"",...overrides});apps.push(instance);return instance;
  }
  const native=await app();
  const url=(aid,kind)=>"?"+new URLSearchParams({cycle:cycleId,aid:String(aid),kind}).toString();
  const get=(server,tail)=>fetch(server.base+"/api/seasonal/progression"+tail,{signal:AbortSignal.timeout(12_000)});
  for(const [tail,want,error] of [
    ["",400,"Invalid progression request"],["?cycle=wrong&aid=1&kind=tempo",404,"Seasonal progression unavailable"],
    [url(1,"tempo")+"&aid=2",400,"Invalid progression request"],
    [url("01","tempo"),400,"Invalid progression request"],[url(1,"bad"),400,"Invalid progression request"],
    [url(1,"form")+"&mode=regular",400,"Invalid progression request"],
    [url(999,"tempo"),404,"Season cycle not found"],
  ]){
    const response=await get(native,tail);
    assert.equal(response.status,want,await response.clone().text());
    assert.equal(response.headers.get("cache-control"),"no-store");
    assert.deepEqual(await response.json(),{error});
  }
  for(const kind of ["cumulative","tempo","form"]){
    const response=await get(native,url(1,kind));
    assert.equal(response.status,200,await response.clone().text());
    assert.equal(response.headers.get("x-statistics-stale"),"0");
    assert.equal(response.headers.get("cache-control"),"no-store");
    assert.deepEqual(await response.json(),expected[kind],kind);
    const parallel=await Promise.all(Array.from({length:5},()=>get(native,url(1,kind))));
    for(const hit of parallel){
      assert.equal(hit.headers.get("x-statistics-generated-at"),response.headers.get("x-statistics-generated-at"));
      assert.deepEqual(await hit.json(),expected[kind],kind);
    }
  }
  const off=await app({SEASONAL_ENABLED:"false"});
  assert.equal((await get(off,"")).status,404);
  const absent=file("not-created");
  const staleApp=await app({PROGRESSION_SQLITE_PATH:absent});
  const stale=await get(staleApp,url(1,"form"));
  assert.equal(stale.status,200);
  assert.equal(stale.headers.get("x-statistics-stale"),"1");
  assert.equal(stale.headers.get("retry-after"),"5");
  assert.deepEqual(await stale.json(),expected.form);
  const unavailable=await app({PROGRESSION_SQLITE_PATH:absent,AVERAGE_PUBLICATION_SQLITE_PATH:file("empty-cache")});
  const no=await get(unavailable,url(1,"form"));
  assert.equal(no.status,503);
  assert.equal(existsSync(absent),false);
  assert.equal((await get(native,"/"+url(1,"cumulative"))).status,200);
  db.prepare("UPDATE progression_snapshots SET experience=experience+8000 WHERE aid=1 AND pmc_raids=52").run();
  const updated=await actualBundle({mode,cycleId,aid:1});
  assert.notDeepEqual(updated.cumulative,expected.cumulative);
  let current;
  for(let n=0;n<40;n++){
    current=await get(native,url(1,"cumulative"));
    if(current.headers.get("x-statistics-stale")==="0")break;
    await current.arrayBuffer();
    await new Promise(resolve=>setTimeout(resolve,30));
  }
  assert.equal(current?.headers.get("x-statistics-stale"),"0");
  assert.deepEqual(await current.json(),updated.cumulative);
});
