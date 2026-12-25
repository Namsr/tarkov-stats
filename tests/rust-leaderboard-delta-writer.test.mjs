import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { initializeLeaderboardSchema, publishLeaderboardScope, updateLeaderboardScope } from "../lib/leaderboard/publication.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const scope="regular";
const meta={formulaVersion:3,params:{weight:[0.3,0.7],label:"fixture"},meta:{processed:18,threshold:20}};
const order=(aid,sort,key)=>({aid,sort,key:[...key,0,0,0,0]});
function candidate(aid,status,score,orders=[]){
  return{aid,member:{aid,nickname:"Fixture "+aid,sourceUpdatedAt:1200+aid,sourceRevision:aid,parserVersion:4,
    metricVersion:5,sourceFingerprint:"synthetic-fingerprint-"+aid,status,score,
    stats:{hours:aid*100,kills:aid%10,extra:{confidence:0.6,recent:[1,2,3]}}},orders};
}

test("native leaderboard delta preserves dense mixed-sort ordinals, revisions and atomic cursor", {timeout:45_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-leaderboard-delta-"));
  function file(name){return join(dir,name);}
  let count=0;
  let rust, ts;
  try{
    rust = new DatabaseSync(file("native.db"));
    ts = new DatabaseSync(file("legacy.db"));
    for(const db of [rust,ts])initializeLeaderboardSchema(db);
    const writes=[
      candidate(1,"ranked",25.5,[order(1,"primary",[25.5,1]),order(1,"hours",[100,1])]),
      candidate(2,"ranked",35,[order(2,"primary",[35,0]),order(2,"hours",[200,2]),order(2,"kd",[9,2])]),
      candidate(3,"insufficient_sample",null,[order(3,"primary",[25.5,2])]),
      candidate(4,"missing_metrics",null),candidate(5,"excluded",null),
    ];
    const output=()=>{
      const selections={
        leaderboard_current:"scope",leaderboard_generations:"scope,generation",
        leaderboard_members:"scope,generation,aid",leaderboard_order:"scope,generation,sort,aid",
        leaderboard_state:"scope",leaderboard_source_cursor:"mode",
      };
      return db=>Object.fromEntries(Object.entries(selections).map(([table,orderBy])=>[
        table,db.prepare("SELECT * FROM "+table+" ORDER BY "+orderBy).all().map(row=>Object.fromEntries(
          Object.entries(row).map(([name,value])=>[name,name.endsWith("_json")?JSON.parse(value):value]))),
      ]));
    };
    const seen=output();
    for(const db of [rust,ts]){
      publishLeaderboardScope(db,scope,meta,writes,[],1000,1200,{mode:"regular",changeId:12},null);
      publishLeaderboardScope(db,"pve",meta,writes,[],1000,1200,{mode:"pve",changeId:7},null);
    }
    const header=(at,token,changeId,metadata=meta)=>({scope,metadata,startedAt:at-12,
      generatedAt:at,expectedCurrent:token,sourceCursor:{mode:"regular",changeId}});
    const run=(definition,data,complete=true)=>{
      const input=file("stage-"+(++count)+".ndjson");
      const lines=[definition,...data,...(complete?[{end:true}]:[])];
      writeFileSync(input,lines.map(row=>JSON.stringify(row)).join("\n")+"\n");
      return exec(rustBackendBinary(),["write-leaderboard-delta",file("native.db"),input],{
        encoding:"utf8",timeout:10_000,env:{PATH:""},
      }).then(({stdout})=>JSON.parse(stdout));
    };
    const token={generation:1200,generatedAt:1200};
    const change=header(1400,token,22);
    const onlyRevision=structuredClone(writes[1]);
    onlyRevision.member.sourceRevision=102;
    const newLeader=candidate(3,"ranked",90,[order(3,"primary",[90,2]),order(3,"hours",[300,2]),order(3,"kd",[11,1])]);
    const changes=[
      {aid:1,member:null,orders:[]},onlyRevision,newLeader,
      candidate(4,"ranked",65,[order(4,"primary",[65,4]),order(4,"kd",[3,2])]),
      {aid:50,member:null,orders:[]},
    ];
    const freeze=t.mock.method(Date,"now",()=>1400);
    const old=updateLeaderboardScope(ts,scope,1200,meta,changes,change.startedAt,change.sourceCursor,1200);
    const next=await run(change,changes);
    freeze.mock.restore();
    assert.deepEqual({...next,ordinalMs:old.ordinalMs},{...old,generatedAt:1400});
    assert.deepEqual(seen(rust),seen(ts));
    assert.deepEqual(rust.prepare("SELECT aid,ordinal FROM leaderboard_order WHERE scope='regular' AND sort='primary' ORDER BY ordinal").all()
      .map(row=>[row.aid,row.ordinal]),[[3,1],[4,2],[2,3]]);
    const before=seen(rust);
    await assert.rejects(run(change,changes),/leaderboard publication changed/);
    const newest=header(1600,{generation:1200,generatedAt:1400},25);
    await assert.rejects(run(newest,changes,false),/final end record/);
    await assert.rejects(run(newest,[...changes,changes[1]]),/invalid leaderboard delta candidate/);
    await assert.rejects(run({...newest,metadata:{...meta,formulaVersion:4}},changes),/same formula version/);
    assert.deepEqual(seen(rust),before);
    const two=await Promise.allSettled([run(newest,[]),run(newest,[])]);
    assert.equal(two.filter(item=>item.status==="fulfilled").length,1);
    assert.equal(two.filter(item=>item.status==="rejected").length,1);
    assert.equal(rust.prepare("SELECT generated_at AS n FROM leaderboard_current WHERE scope='regular'").get().n,1600);
    assert.equal(rust.prepare("SELECT generation AS n FROM leaderboard_current WHERE scope='regular'").get().n,1200);
    const clamped=await run(header(1600,{generation:1200,generatedAt:1600},26),[]);
    assert.equal(clamped.generation,1200);
    assert.equal(clamped.generatedAt,1601,"return the committed watermark, not the input clock");
    assert.equal(rust.prepare("SELECT generated_at AS n FROM leaderboard_current WHERE scope='regular'").get().n,1601);
    assert.equal(rust.prepare("SELECT change_id AS n FROM leaderboard_source_cursor WHERE mode='regular'").get().n,26);
    assert.equal(rust.prepare("SELECT change_id AS n FROM leaderboard_source_cursor WHERE mode='pve'").get().n,7);
  } finally {
    try { rust?.close(); } finally {
      try { ts?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});
