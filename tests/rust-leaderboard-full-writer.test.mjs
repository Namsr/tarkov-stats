import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { initializeLeaderboardSchema, publishLeaderboardScope } from "../lib/leaderboard/publication.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const meta={formulaVersion:3,params:{weight:[0.3,0.7],label:"fixture"},meta:{processed:18,threshold:20}};
const key=(a,b)=>[a,b,0,0,0,0];
const order=(aid,sort,key,ordinal)=>({aid,sort,key,...(ordinal?{ordinal}:{})});
function candidate(aid,status,score,orders=[]){
  return{member:{aid,nickname:"Fixture "+aid,sourceUpdatedAt:1200+aid,sourceRevision:aid,parserVersion:4,
    metricVersion:5,sourceFingerprint:"synthetic-fingerprint-"+aid,status,score,
    stats:{hours:aid*100,kills:aid%10,extra:{confidence:0.6,recent:[1,2,3]}}},orders};
}

test("native full leaderboard generations match TS ranks and preserve the last valid publication", {timeout:45_000},async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-leaderboard-full-"));
  function file(name){return join(dir,name);}
  let count=0;
  let rust, ts;
  try{
    rust = new DatabaseSync(file("native.db"));
    ts = new DatabaseSync(file("legacy.db"));
    initializeLeaderboardSchema(ts);
    const stage=(header,rows,append=true)=>{
      const input=file("stage-"+(++count)+".ndjson");
      const lines=[header,...rows,...(append?[{end:true}]:[])];
      writeFileSync(input,lines.map(row=>JSON.stringify(row)).join("\n")+"\n");
      return input;
    };
    const call=(header,rows,append=true,database=file("native.db"))=>{
      const input=stage(header,rows,append);
      return exec(rustBackendBinary(),["write-leaderboard-snapshot",database,input],{
        encoding:"utf8",timeout:10_000,env:{PATH:""},
      }).then(({stdout})=>JSON.parse(stdout));
    };
    function snapshot(db){
      const selections={
        leaderboard_current:"scope",leaderboard_generations:"scope,generation",
        leaderboard_members:"scope,generation,aid",leaderboard_order:"scope,generation,sort,aid",
        leaderboard_state:"scope",leaderboard_source_cursor:"mode",
      };
      return Object.fromEntries(Object.entries(selections).map(([table,orderBy])=>[
        table,db.prepare("SELECT * FROM "+table+" ORDER BY "+orderBy).all().map(row=>Object.fromEntries(
          Object.entries(row).map(([key,value])=>[key,key.endsWith("_json")?JSON.parse(value):value]))),
      ]));
    }
    const writes=[
      candidate(1,"ranked",25.5,[order(1,"primary",key(25.5,1)),order(1,"hours",key(211,1),2)]),
      candidate(2,"ranked",35,[order(2,"primary",key(35,0)),order(2,"hours",key(312,5),1)]),
      candidate(3,"insufficient_sample",null,[order(3,"primary",key(25.5,2))]),
      candidate(4,"missing_metrics",null),candidate(5,"excluded",null),candidate(6,"inactive",null),
      candidate(7,"season_unverified",null),candidate(8,"reference_unavailable",null),
    ];
    const extra=[order(1,"kd",key(4.5,5)),order(2,"kd",key(4.5,4))];
    const headers=(scope,at,expectedCurrent,sourceCursor)=>({scope,metadata:meta,startedAt:at-12,
      generatedAt:at,expectedCurrent,sourceCursor});
    let token=null,prev;
    for(const [at,cursor] of [[1200,12],[1200,14],[1205,9]]){
      const h=headers("seasonal:fixture",at,token,{mode:"seasonal:fixture",changeId:cursor});
      const old=publishLeaderboardScope(ts,h.scope,h.metadata,writes,extra,h.startedAt,h.generatedAt,h.sourceCursor,h.expectedCurrent);
      const fresh=await call(h,[...writes,...extra.map(value=>({order:value}))]);
      assert.deepEqual(fresh,{...old,generatedAt:at});
      assert.deepEqual(snapshot(rust),snapshot(ts));
      prev=h;
      token={generation:fresh.generation,generatedAt:at};
    }
    assert.equal(rust.prepare("SELECT COUNT(*) AS n FROM leaderboard_generations").get().n,2);
    assert.equal(rust.prepare("SELECT change_id AS n FROM leaderboard_source_cursor").get().n,14);
    const other=headers("arena:blastGang:4:after-pve",1300,null,{mode:"arena",changeId:4});
    publishLeaderboardScope(ts,other.scope,other.metadata,writes,[],other.startedAt,other.generatedAt,other.sourceCursor,other.expectedCurrent);
    await call(other,writes);
    const before=snapshot(rust);
    assert.deepEqual(before,snapshot(ts));
    await assert.rejects(call(prev,writes),/leaderboard publication changed/);
    const next=headers("seasonal:fixture",1400,token,{mode:"seasonal:fixture",changeId:99});
    await assert.rejects(call(next,writes,false),/final end record/);
    await assert.rejects(call(next,[...writes,{order:order(999,"primary",key(2,7))}]),/order without a candidate/);
    await assert.rejects(call(next,[...writes,writes[0]]),/UNIQUE constraint/);
    await assert.rejects(call(next,[...writes,{end:true},writes[0]],false),/final end record/);
    const withoutToken={...next};delete withoutToken.expectedCurrent;
    await assert.rejects(call(withoutToken,writes),/expectedCurrent/);
    assert.deepEqual(snapshot(rust),before);
    const no=file("missing.db");
    await assert.rejects(call(next,writes,true,no),/explicit existing/);
    assert.equal(existsSync(no),false);
    const concurrent=await Promise.allSettled([call(next,writes),call(next,writes)]);
    assert.equal(concurrent.filter(r=>r.status==="fulfilled").length,1);
    assert.equal(concurrent.filter(r=>r.status==="rejected").length,1);
    assert.equal(rust.prepare("SELECT change_id AS n FROM leaderboard_source_cursor WHERE mode='seasonal:fixture'").get().n,99);
    assert.equal(rust.prepare("SELECT COUNT(*) AS n FROM leaderboard_generations WHERE scope=?").get(other.scope).n,1);
    assert.equal(rust.prepare("SELECT COUNT(*) AS n FROM leaderboard_generations WHERE scope=?").get(next.scope).n,2);
  } finally {
    try { rust?.close(); } finally {
      try { ts?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});
