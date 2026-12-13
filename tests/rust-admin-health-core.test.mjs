import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { createAnalyticsStore } from "../lib/admin/analytics-db.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

test("native detailed diagnostics preserve successful percentiles, grouped risk, and active errors", async()=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-admin-health-core-"));
  const file=join(dir,"admin.db");
  const db=new DatabaseSync(file);
  const own=promisify(execFile);
  const now=1_800_000_004_000;
  try{
    const store=createAnalyticsStore(db,{progressionDbPath:null});
    const add=db.prepare("INSERT INTO request_events(occurred_at,host,operation,mode,aid,outcome,status,latency_ms,request_id,storage,failure_stage,error_code,source,cache,profile_ms,range_bounds_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)");
    const hour=3_600_000;
    const day=24*hour;
    // Enough successes per bucket to observe nearest-rank p99 distinct from max.
    for(let i=0;i<123;i++){
      add.run(now-(4_100+i*170),"tarkovstats.ru","player_profile","regular",1,"success",200,i+5,null,null,null,null,"cache","hit",i%7===0?0:null,i===1?10:null);
    }
    for(const [delta,host,operation,mode,aid,outcome,status,latency,stage,storage,source] of [
      [50_000,"tarkovstats.ru","player_profile","regular",1,"error",503,5000,"upstream",null,"upstream"],
      [50_100,"tarkovstats.ru","player_profile","regular",2,"error",503,5001,null,"unavailable",null],
      [900_010,"tarkovstats.ru","player_profile","regular",2,"error",503,1200,null,"unavailable",null],
      [900_000,"tarkovstats.online","player_profile","pve",3,"rate_limited",429,5022,null,null,null],
      [2_000,"tarkovstats.online","risk_evaluation","pve",3,"error",503,8000,"storage",null,null],
      [2_300,"tarkovstats.online","risk_evaluation","pve",3,"success",200,4500,null,null,null],
      [2_500,"tarkovstats.online","player_search",null,100,"not_found",404,20,null,null,null],
      [3_100,"tarkovstats.online","player_search",null,100,"error",500,25,null,null,null],
      [5_100,"tarkovstats.online","player_profile","regular",2,"unavailable",424,6020,null,null,null],
      [5*day,"tarkovstats.ru","cohort","regular",2,"success",200,31,null,null,null],
      [8*day,"tarkovstats.ru","player_profile","regular",4,"error",501,500,"application",null,null],
      [24*day,"tarkovstats.ru","player_profile","arena",1,"error",500,1000,"upstream",null,"upstream"],
      [45*day,"tarkovstats.ru","player_profile","regular",2,"success",200,600,null,null,null],
      [91*day,"tarkovstats.ru","player_profile","regular",2,"success",200,600,null,null,null],
      [0,"tarkovstats.ru","player_profile","regular",2,"error",503,600,null,null,null],
    ]){
      add.run(now-delta,host,operation,mode,aid,outcome,status,latency,"synthetic"+delta,
        storage,stage,latency===5001?"source_fixture":null,source,null,4,0);
    }
    const version=db.prepare("PRAGMA data_version").get().data_version;
    const read=(query,path=file)=>own(rustBackendBinary(),[
      "read-admin-health-diagnostics",new URLSearchParams(query).toString(),String(now),
    ],{encoding:"utf8",timeout:10_000,env:{PATH:"",ADMIN_ANALYTICS_SQLITE_PATH:path}}).then(({stdout})=>JSON.parse(stdout));
    for(const period of ["15m","24h","7d","30d","90d"]){
      for(const domain of ["all","tarkovstats.ru","tarkovstats.online"]){
        const {health}=store.summary(period,domain,now);
        const {operations,...expected}=health;
        const actual=await read({period,domain});
        const grouped=operations.flatMap(({operation,mode,series})=>series.map(point=>({...point,operation,mode})));
        const stable=points=>points.sort((a,b)=>a.at-b.at||a.operation.localeCompare(b.operation)||String(a.mode).localeCompare(String(b.mode)));
        assert.deepEqual(stable(actual.operationSeries),stable(grouped));
        delete actual.operationSeries;
        assert.deepEqual(actual,Object.fromEntries(Object.keys(actual).map(key=>[key,expected[key]])),period+":"+domain);
      }
    }
    const data=await read({period:"7d",domain:"tarkovstats.online"});
    assert.ok(!data.issues.some(row=>row.operation==="risk_evaluation"));
    assert.ok(data.slowRequests.some(row=>row.operation==="risk_evaluation"));
    assert.ok(data.operationSeries.some(row=>row.operation==="risk_evaluation"));
    assert.equal(db.prepare("PRAGMA data_version").get().data_version,version);
    const missing=join(dir,"missing.db");
    await assert.rejects(read({},missing),/unavailable/);
    assert.equal(existsSync(missing),false);
  }finally{db.close();rmSync(dir,{recursive:true,force:true});}
});
