import assert from "node:assert/strict";
import { execFile, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { rustCohortBinary, syntheticCohortRows } from "./fixtures/rust-cohort-data.mjs";
import { ARENA_TEST_MODES, syntheticArenaRows } from "./fixtures/rust-arena-seasonal-data.mjs";
import { createSeasonalPopulationFixture, seasonalPopulationRows, SEASONAL_TEST_CYCLE } from "./fixtures/rust-seasonal-population-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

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

test("offline native average refresh runs the actual Rust worker for all four SQLite scopes", {timeout:45_000},async()=>{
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
