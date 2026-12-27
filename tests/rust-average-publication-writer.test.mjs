import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { beginAveragePublication, markAveragePublicationDirty, publishAverageScope, resetAveragePublicationForTests } from "../lib/average-publication.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const STATS=["trimmed_mean","median"],PERIODS=["all","90d"];
const MODES=["teamFight","lastHero","checkpoint","blastGang","shootOutDuo"];
function batches(scope,revision){
  const payloads={};
  const counts=Object.fromEntries(["hours","total_raids","pmc_raids","scav_raids","survival_rate","kd_ratio",
    "pmc_kd_ratio","kills_per_raid","total_kills","deaths","killed_pmc","run_through","longest_win_streak",
    "achv_count","level","prestige","pmc_survival_rate"].map(key=>[key,0]));
  if(scope==="arena"){
    for(const mode of MODES)for(const statistic of STATS){
      payloads["standard:"+mode+":"+statistic]={filterIdentity:{mode,statistic,dimension:"matches",metric:"players",
        minMatches:null,maxMatches:null,minHours:null,maxHours:null}, sample:{revision,players:22}};
    }
  }else{
    const seasonal=scope.startsWith("seasonal:");
    for(const statistic of STATS)for(const period of PERIODS){
      payloads["standard:"+statistic+":"+period]={mode:seasonal?"seasonal":scope,cycleId:seasonal?scope.slice(9):"persistent",
        dimension:"hours",metric:"players",statistic,period,
        ...(seasonal?{total:0,averages:null,buckets:[],bounds:{min:0,max:5000},metricCounts:counts}:{}),sample:{revision,players:30}};
    }
  }
  return payloads;
}
function dump(db){
  return Object.fromEntries(Object.entries({average_publication_current:"scope",
    average_publication_payloads:"scope,generation,variant",average_publication_state:"scope",statistics_response_cache:"cache_key"})
    .map(([table,order])=>[table,db.prepare("SELECT * FROM "+table+" ORDER BY "+order).all().map(row=>Object.fromEntries(
      Object.entries(row).map(([name,value])=>[name,name==="payload_json"?JSON.parse(value):value]),
    ))]));
}
function makeClient(dir,db){
  let n=0;
  return (batch,file=db)=>{
    const staged=join(dir,`batch-${++n}.json`);
    writeFileSync(staged,JSON.stringify(batch));
    return exec(rustBackendBinary(),["write-average-publication",file,staged],
      {env:{PATH:""},encoding:"utf8",timeout:10_000}).then(({stdout})=>JSON.parse(stdout));
  };
}

test("complete average scopes match TS commits, retention and dirty-during-calculation state",async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-average-generation-"));
  t.after(() => removeClosedFixture(t, dir));
  const file=join(dir,"native.db"),legacy=join(dir,"legacy.db");
  const original=process.env.AVERAGE_PUBLICATION_SQLITE_PATH,enabled=process.env.AVERAGE_PUBLICATIONS_ENABLED,playersPath=process.env.SQLITE_PATH;
  const run=makeClient(dir,file);
  let native,old;
  try{
    native=new DatabaseSync(file);
    old=new DatabaseSync(legacy);
    resetAveragePublicationForTests();
    process.env.AVERAGE_PUBLICATION_SQLITE_PATH=legacy;
    process.env.AVERAGE_PUBLICATIONS_ENABLED="true";
    process.env.SQLITE_PATH=file;
    for(const scope of ["regular","pve","seasonal:fall-4","arena"]){
      let expectedCurrent=null;
      for(let attempt=1;attempt<=3;attempt++){
        const startedAt=1000+attempt*10,generatedAt=startedAt+5;
        const payloads=batches(scope,attempt);
        await beginAveragePublication(scope,startedAt);
        if(attempt>1){
          const dirty=attempt===3?startedAt+1:startedAt-1;
          await markAveragePublicationDirty(scope,dirty);
          native.prepare("UPDATE average_publication_state SET dirty_at=? WHERE scope=?").run(dirty,scope);
        }
        const original=await publishAverageScope(scope,new Map(Object.entries(payloads)),startedAt,generatedAt);
        const result=await run({scope,expectedCurrent,startedAt,generatedAt,payloads});
        assert.deepEqual(result,original);
        expectedCurrent={generation:result.generation,generatedAt:result.generatedAt};
        assert.deepEqual(dump(native),dump(old));
      }
    }
    assert.equal(native.prepare("SELECT COUNT(*) AS n FROM average_publication_state WHERE dirty_at>0").get().n,4);
    assert.equal(native.prepare("SELECT COUNT(DISTINCT generation) AS n FROM average_publication_payloads WHERE scope='arena'").get().n,2);
  }finally{
    try { resetAveragePublicationForTests(); } finally {
      if(original===undefined)delete process.env.AVERAGE_PUBLICATION_SQLITE_PATH;else process.env.AVERAGE_PUBLICATION_SQLITE_PATH=original;
      if(enabled===undefined)delete process.env.AVERAGE_PUBLICATIONS_ENABLED;else process.env.AVERAGE_PUBLICATIONS_ENABLED=enabled;
      if(playersPath===undefined)delete process.env.SQLITE_PATH;else process.env.SQLITE_PATH=playersPath;
      try { old?.close(); } finally { native?.close(); }
    }
  }
});

test("incomplete, superseded or rejected average batches cannot replace serving data",async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-average-rejected-batch-"));
  t.after(() => removeClosedFixture(t, dir));
  const file=join(dir,"native.db");
  const run=makeClient(dir,file);
  let native;
  try{
    native=new DatabaseSync(file);
    const scope="seasonal:cycle-A",payloads=batches(scope,1);
    const first={scope,expectedCurrent:null,startedAt:1100,generatedAt:1250,payloads};
    const initial=await run(first),before=dump(native);
    const next={...first,startedAt:1300,generatedAt:1400,expectedCurrent:{generation:initial.generation,generatedAt:initial.generatedAt}};
    const broken={...next,payloads:{...payloads}};delete broken.payloads["standard:median:all"];
    await assert.rejects(run(broken),/incomplete average/);
    const unreadable=structuredClone(next);
    delete unreadable.payloads["standard:median:90d"].metricCounts;
    await assert.rejects(run(unreadable),/variant/);
    assert.deepEqual(dump(native),before,"a body rejected by the serving endpoint must not displace live data");
    const wrong={...next,payloads:batches("seasonal:other-cycle",1)};
    await assert.rejects(run(wrong),/variant identity does not match/);
    const without={...next};delete without.expectedCurrent;
    await assert.rejects(run(without),/expectedCurrent/);
    const oversized={...next,payloads:{...payloads,"standard:median:90d":{...payloads["standard:median:90d"],body:"x".repeat(1024*1024)}}};
    await assert.rejects(run(oversized),/native reader limit/);
    await assert.rejects(run({...next,expectedCurrent:null}),/changed during calculation/);
    const missing=join(dir,"absent.db");await assert.rejects(run(next,missing),/existing explicit SQLite/);
    assert.equal(existsSync(missing),false);
    native.exec("CREATE TRIGGER blocked_publication BEFORE UPDATE ON average_publication_current BEGIN SELECT RAISE(ABORT,'publication rejected'); END;");
    await assert.rejects(run(next),/publication rejected/);
    assert.deepEqual(dump(native),before);
    native.exec("DROP TRIGGER blocked_publication;");
    const race=await Promise.allSettled([run(next),run(next)]);
    assert.equal(race.filter(row=>row.status==="fulfilled").length,1);
    assert.equal(race.filter(row=>row.status==="rejected").length,1);
  }finally{native?.close();}
});
