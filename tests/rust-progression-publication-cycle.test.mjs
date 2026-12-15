import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { materializePersistentProgression } from "../lib/regular-progression.ts";
import { upsertSqliteSeasonCycle } from "../lib/seasonal/storage.ts";

const {createSqliteProgressionStore}=await import("../lib/progression-db.ts");
const exec=promisify(execFile);
const CLI="materialize-progression-due",day=86_400_000;
const ready=(file,settings={})=>exec(rustBackendBinary(),[
  CLI,file,
],{env:{PATH:"",SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:"season-1",SEASONAL_STARTS_AT:"2020-01-01",
  SEASONAL_UPSTREAM_CONTRACT:"direct_profile",...settings},encoding:"utf8",timeout:40_000}).then(({stdout})=>JSON.parse(stdout));
const latest=(db,mode)=>db.prepare("SELECT c.generation,c.generated_at,g.payload FROM progression_population_current c "+
  "JOIN progression_population_generations g USING(mode,cycle_id,generation) WHERE c.mode=?").get(mode);

test("due progression runs native normalization, aggregate refresh and saved population publication", {timeout:90_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-progression-due-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"profiles.db"),db=new DatabaseSync(file);
  try{
    createSqliteProgressionStore(db);
    await assert.rejects(ready(file),/configured Seasonal cycle must first be enabled/);
    const ts=Date.parse("2026-02-01T20:59:00Z");
    upsertSqliteSeasonCycle(db,{cycleId:"season-1",startsAt:Date.parse("2020-01-01"),endsAt:null,enabled:true,upstreamContract:"direct_profile"});
    upsertSqliteSeasonCycle(db,{cycleId:"disabled",startsAt:ts-day,endsAt:null,enabled:false,upstreamContract:"direct_profile"});
    const put=db.prepare("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,"+
      "captured_at,local_date,series_id,nickname,stats_json) VALUES(?,'persistent',?,?,?,?,'legacy',99,?,?)");
    for(const mode of ["regular","pve"]){
      for(let aid=1;aid<=30;aid++){
        for(let i=0;i<5;i++){
          const date=ts+i*day,raids=10+aid+i*4;
          const stats={nickname:"Synthetic "+aid,hoursPlayed:100+raids/3,experience:1000+raids*100,pmcRaids:raids,
            scavRaids:3,pmcSurvived:raids/2,pmcDeaths:raids/2,pmcKills:raids*2,killedPmc:raids};
          put.run(mode,aid,date,date,date+100,stats.nickname,JSON.stringify(stats));
        }
        if(mode==="pve")materializePersistentProgression(db,mode,aid,{refreshAggregates:false});
      }
    }
    const first=await ready(file);
    assert.deepEqual(first.scopes.map(item=>[item.mode,item.cycleId,item.status]),
      [["regular","persistent","published"],["pve","persistent","published"],["seasonal","season-1","published"]]);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_normalizations WHERE mode='regular'").get().n,30);
    assert.ok(db.prepare("SELECT COUNT(*) AS n FROM daily_aggregates WHERE mode='regular'").get().n>0);
    for(const mode of ["regular","pve","seasonal"])assert.ok(JSON.parse(latest(db,mode).payload).average);
    assert.ok((await ready(file)).scopes.every(scope=>scope.status==="skipped"));
    db.prepare("UPDATE progression_population_current SET generated_at=? WHERE mode='regular'").run(Date.now()-7*60*60_000);
    const previous=latest(db,"regular"),savedPve=latest(db,"pve");
    db.exec("CREATE TRIGGER broken_population BEFORE INSERT ON progression_population_generations WHEN NEW.mode='regular' "+
      "BEGIN SELECT RAISE(ABORT,'population interrupted'); END;");
    await assert.rejects(ready(file),error=>error.code===1&&JSON.parse(error.stdout).scopes[0].phase==="publication");
    assert.deepEqual(latest(db,"regular"),previous);
    assert.deepEqual(latest(db,"pve"),savedPve);
    db.exec("DROP TRIGGER broken_population;");
    const recovered=await ready(file);
    assert.deepEqual(recovered.scopes.map(item=>[item.mode,item.status]),
      [["regular","published"],["pve","skipped"],["seasonal","skipped"]]);
    assert.deepEqual(latest(db,"pve"),savedPve);

    const expire = db.prepare("UPDATE progression_population_current SET generated_at=? WHERE mode=?");
    expire.run(Date.now()-7*60*60_000,"regular");
    expire.run(Date.now()-7*60*60_000,"pve");
    const retained = latest(db,"regular"), beforePve = latest(db,"pve");
    const regularAggregates = () => db.prepare("SELECT * FROM daily_aggregates WHERE mode='regular' ORDER BY cycle_id,local_date,kind,dimension,bucket_min").all();
    const regularGenerations = () => db.prepare("SELECT * FROM progression_population_generations WHERE mode='regular' ORDER BY cycle_id,generation").all();
    const beforeAggregates = regularAggregates(), beforeGenerations = regularGenerations();
    assert.ok(beforeAggregates.length>0);
    // Force a zero-row CAS result on a valid existing generation without depending
    // on scheduling two SQLite writers at a particular instant.
    db.exec("CREATE TRIGGER supersede_aggregates BEFORE UPDATE ON progression_materializations WHEN NEW.mode='regular' " +
      "BEGIN SELECT RAISE(IGNORE); END;");
    await assert.rejects(ready(file),error=>{
      assert.equal(error.code,75);
      assert.deepEqual(JSON.parse(error.stdout).scopes.map(({mode,cycleId,status})=>[mode,cycleId,status]),
        [["regular","persistent","aggregates_superseded"],["pve","persistent","published"],["seasonal","season-1","skipped"]]);
      return true;
    });
    assert.deepEqual(latest(db,"regular"),retained);
    assert.deepEqual(regularAggregates(),beforeAggregates);
    assert.deepEqual(regularGenerations(),beforeGenerations);
    assert.ok(latest(db,"pve").generation>beforePve.generation);
    db.exec("DROP TRIGGER supersede_aggregates;");
    const resumed=await ready(file);
    assert.deepEqual(resumed.scopes.map(item=>[item.mode,item.status]),
      [["regular","published"],["pve","skipped"],["seasonal","skipped"]]);
    assert.ok(latest(db,"regular").generation>retained.generation);

    expire.run(Date.now()-7*60*60_000,"regular");
    expire.run(Date.now()-7*60*60_000,"pve");
    const populationBefore=latest(db,"regular"), pveBefore=latest(db,"pve");
    const aggregateCheckpoint=() => db.prepare("SELECT generation FROM progression_materializations WHERE mode='regular' AND cycle_id='persistent'").get().generation;
    const aggregateBefore=aggregateCheckpoint();
    db.exec("CREATE TRIGGER supersede_population BEFORE UPDATE ON progression_population_current WHEN NEW.mode='regular' " +
      "BEGIN SELECT RAISE(IGNORE); END;");
    await assert.rejects(ready(file),error=>{
      assert.equal(error.code,75);
      const { scopes }=JSON.parse(error.stdout);
      assert.deepEqual(scopes.map(({mode,cycleId,status})=>[mode,cycleId,status]),
        [["regular","persistent","population_superseded"],["pve","persistent","published"],["seasonal","season-1","skipped"]]);
      assert.equal(scopes[0].publication,undefined);
      assert.equal(scopes[0].current.generation,populationBefore.generation);
      return true;
    });
    assert.ok(aggregateCheckpoint()>aggregateBefore,"the aggregate was accepted before rejecting the population promotion");
    assert.deepEqual(latest(db,"regular"),populationBefore);
    assert.ok(latest(db,"pve").generation>pveBefore.generation);
    db.exec("DROP TRIGGER supersede_population;");
    assert.deepEqual((await ready(file)).scopes.map(item=>[item.mode,item.status]),
      [["regular","published"],["pve","skipped"],["seasonal","skipped"]]);
    assert.ok(latest(db,"regular").generation>populationBefore.generation);
  }finally{db.close();}
});
