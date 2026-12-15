import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { materializePersistentProgression } from "../lib/regular-progression.ts";
import { encodeStorageJson } from "../lib/storage-json.ts";

const {createSqliteProgressionStore}=await import("../lib/progression-db.ts");
const exec=promisify(execFile);
const CLI="normalize-pending-progression",day=86_400_000;
const ready=(file,mode,limit)=>exec(rustBackendBinary(),[
  CLI,file,mode,...(limit===undefined?[]:[String(limit)]),
],{env:{PATH:""},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
const stats=(raids)=>({nickname:"Synthetic",hoursPlayed:100+raids/3,experience:1000+raids*100,
  pmcRaids:raids,scavRaids:3,pmcSurvived:raids/2,pmcDeaths:raids/2,pmcKills:raids*2,killedPmc:raids});
const tables=["progression_snapshots","progression_intervals","player_profiles","progression_normalizations","progression_personal_revisions"];
const dump=(db)=>Object.fromEntries(tables.map(name=>[name,db.prepare(
  `SELECT * FROM ${name} ORDER BY mode,cycle_id,aid`,
).all()]));
function seed(db,mode,cycle,aid){
  const put=db.prepare("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,"+
    "captured_at,local_date,series_id,nickname,stats_json) VALUES(?,?,?,?,?,?,'legacy',99,?,?)");
  const ts=Date.parse("2026-02-01T20:59:00Z");
  for(let i=0;i<3;i++){
    const date=ts+i*day,payload={...stats(aid*2+i*4),padding:"example".repeat(900)};
    put.run(mode,cycle,aid,date,date,date+100,"Legacy",i===0?encodeStorageJson(payload):JSON.stringify(payload));
  }
}

test("native pending normalization processes only the outdated persistent identities",async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-normalize-pending-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"profiles.db"),native=new DatabaseSync(file);
  let legacy;
  try{
    legacy=new DatabaseSync(":memory:");
    for(const db of [native,legacy]){
      createSqliteProgressionStore(db);
      for(const aid of [1,2,3])seed(db,"regular","persistent",aid);
      for(const aid of [1,2])seed(db,"pve","persistent",aid);
      seed(db,"seasonal","archived",1);
      db.exec("INSERT INTO excluded_players(aid,reason,created_at) VALUES(3,'fixture',1)");
      for(const aid of [1,2])materializePersistentProgression(db,"regular",aid,{refreshAggregates:false});
      db.exec("UPDATE progression_normalizations SET version=0 WHERE mode='regular' AND aid=2");
    }
    const a=await ready(file,"regular",1);
    assert.deepEqual(a,{mode:"regular",attempted:1,normalized:1,remaining:true});
    materializePersistentProgression(legacy,"regular",2,{refreshAggregates:false});
    assert.deepEqual(dump(native),dump(legacy));
    assert.deepEqual(await ready(file,"regular"),{mode:"regular",attempted:1,normalized:1,remaining:false});
    materializePersistentProgression(legacy,"regular",3,{refreshAggregates:false});
    assert.deepEqual(dump(native),dump(legacy));
    assert.deepEqual(await ready(file,"regular"),{mode:"regular",attempted:0,normalized:0,remaining:false});
    assert.deepEqual(await ready(file,"pve"),{mode:"pve",attempted:2,normalized:2,remaining:false});
    for(const aid of [1,2])materializePersistentProgression(legacy,"pve",aid,{refreshAggregates:false});
    assert.deepEqual(dump(native),dump(legacy));
    native.exec("UPDATE progression_personal_revisions SET revision=revision+1 WHERE mode='regular' AND aid=1");
    assert.equal((await ready(file,"regular")).normalized,1);
    assert.equal((await ready(file,"regular")).normalized,0);
    const missing=join(dir,"missing.db");await assert.rejects(ready(missing,"regular"),/existing progression SQLite/);
    await assert.rejects(ready(file,"regular",0),/invalid pending normalization limit/);
    assert.equal(existsSync(missing),false);
  }finally{try{legacy?.close();}finally{native.close();}}
});

test("interrupted pending normalization preserves already committed players and is retryable",async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-normalize-pending-rollbacks-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"profiles.db"),db=new DatabaseSync(file);
  try{
    createSqliteProgressionStore(db);
    for(const aid of [11,12,13])seed(db,"regular","persistent",aid);
    db.exec("CREATE TRIGGER stop_batch BEFORE INSERT ON progression_intervals WHEN NEW.aid=12 "+
      "BEGIN SELECT RAISE(ABORT,'normalization blocked'); END;");
    await assert.rejects(ready(file,"regular"),/normalization blocked/);
    assert.deepEqual(db.prepare("SELECT aid FROM progression_normalizations").all().map(row=>row.aid),[11]);
    assert.equal(db.prepare("SELECT local_date FROM progression_snapshots WHERE aid=12 LIMIT 1").get().local_date,"legacy");
    db.exec("DROP TRIGGER stop_batch;");
    assert.deepEqual(await ready(file,"regular"),{mode:"regular",attempted:2,normalized:2,remaining:false});
    assert.deepEqual(db.prepare("SELECT aid FROM progression_normalizations ORDER BY aid").all().map(row=>row.aid),[11,12,13]);
  }finally{db.close();}
});
