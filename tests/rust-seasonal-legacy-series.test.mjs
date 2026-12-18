import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

registerHooks({resolve(specifier,context,nextResolve) {
  if(specifier.startsWith("@/"))return {shortCircuit:true,url:pathToFileURL(resolve(specifier.slice(2)+".ts")).href};
  try {return nextResolve(specifier,context);}
  catch(error) {
    if(specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier))return nextResolve(specifier+".ts",context);
    throw error;
  }
}});

test("native Seasonal legacy cumulative/tempo/form keep stored scores, history resets and expanding playtime cohorts", {timeout:45_000},async(t)=>{
  const {queryProgressionSeries}=await import("../lib/seasonal/progression.ts");
  const dir=mkdtempSync(join(tmpdir(),"rust-seasonal-series-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"progression.db");
  let db;
  const exec=promisify(execFile);
  const cycleId="synthetic-winter",mode="seasonal",day=86_400_000;
  const start=Date.UTC(2026,10,5);
  try{
    if (process.platform === "linux") {
      const {stdout:fixture}=await exec(rustBackendBinary(),
        ["init-seasonal-schema","--synthetic-export-sqlite"],{
          env:{PATH:""},timeout:10_000,encoding:"buffer",maxBuffer:2*1024*1024,
        });
      assert.ok(fixture.subarray(0,16).equals(Buffer.from("SQLite format 3\0")));
      writeFileSync(file,fixture,{flag:"wx",mode:0o600});
      db=new DatabaseSync(file);
    } else {
      // Keep the existing fixture setup on OSes without the guarded Linux exporter.
      const {initializeSeasonalSchema}=await import("../lib/seasonal/storage.ts");
      db=new DatabaseSync(file);
      initializeSeasonalSchema(db);
    }
    db.prepare("INSERT INTO season_cycles(mode,cycle_id,starts_at,enabled) VALUES(?,?,?,1)").run(mode,cycleId,start);
    const profile=db.prepare("INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at,confirmed_banned) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)");
    const snapshot=db.prepare("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,series_id,level,experience,pmc_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)");
    const interval=db.prepare("INSERT INTO progression_intervals(mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,tempo_score,form_score,score_sample_n,confidence) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)");
    db.exec("BEGIN IMMEDIATE");
    for(let i=1;i<=247;i++){
      const banned=i===3||i%19===0;
      const hours=i===2?null:i===4?8100:i===5?0:1000+((i%5)-2)*50;
      profile.run(mode,cycleId,i,"Synthetic "+i,start+4*day,start+4*day,hours,21650,120,0,45,75,385,145,start,start+4*day,Number(banned));
      let lastId,lastRaid,lastXp,lastAt;
      for(const [index,raid] of (i===1?[8,12,12,31,9,47,51]:[6+i%4,14+i%4,39+i%3,48+i%4,65+i%6]).entries()){
        const at=start+index*day+i%4,date=new Date(at).toISOString().slice(0,10);
        const seriesId=i===1&&index>=4?2:1;
        const xp=i*160+raid*125+index;
        const id=Number(snapshot.run(mode,cycleId,i,at,at,at,date,seriesId,index===2?null:10+i%5+index,xp,raid,2,4,5,3).lastInsertRowid);
        if(lastId){
          interval.run(mode,cycleId,i,lastId,id,at,date,(at-lastAt)/day,raid<lastRaid?"reset":"valid",xp-lastXp,raid-lastRaid,0,1,1,5,1,
            i%8===0?null:i%100+index+0.125,i%9===0?null:(i*2)%100+index+0.5,i%30===0?null:i%72+index,0.3+(i%7)/20);
        }
        lastId=id;lastRaid=raid;lastXp=xp;lastAt=at;
      }
    }
    db.exec("COMMIT");
    const version=db.prepare("PRAGMA data_version").get().data_version;
    const run=(aid,kind)=>exec(rustBackendBinary(),["read-legacy-seasonal-series",cycleId,String(aid),kind],{
      env:{PATH:"",PROGRESSION_SQLITE_PATH:file},timeout:10_000,encoding:"utf8",
    }).then(({stdout})=>JSON.parse(stdout));
    for(const aid of [1,2,3,4,5,63,9999]){
      for(const kind of ["cumulative","tempo","form"]){
        const expected=queryProgressionSeries(db,{aid,kind,cycleId,mode});
        const actual=await run(aid,kind);
        assert.deepEqual(actual,expected,aid+":"+kind);
        if(aid===1)assert.ok(actual.overall.length>0&&actual.nearby.length>0&&actual.player.length>0);
        if([2,4,5,9999].includes(aid))assert.deepEqual(actual.nearby,[]);
      }
    }
    assert.equal(db.prepare("PRAGMA data_version").get().data_version,version);
  }finally{db?.close();}
});
